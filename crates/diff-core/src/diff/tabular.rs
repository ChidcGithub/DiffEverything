use apache_avro::schema::Schema as AvroSchema;
use apache_avro::types::Value as AvroValue;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::{Field, Row};
use serde_json::{Map, Number, Value, json};
use sha2::{Digest, Sha256};

use crate::diff::serialization::parse_protobuf;

const MAX_ROWS: usize = 2000;
/// Upper bound for the decompressed ORC footer or metadata. These structures
/// are normally tiny; the limit keeps a small compressed file from expanding
/// into an unbounded allocation.
const MAX_ORC_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;

/// Parse a Parquet file into a JSON object containing the schema and rows.
pub fn parse_parquet(bytes: &[u8]) -> Result<Value, String> {
    let reader = SerializedFileReader::new(bytes::Bytes::copy_from_slice(bytes))
        .map_err(|error| format!("Parquet: {error}"))?;
    let file_metadata = reader.metadata().file_metadata();
    let schema = parquet_type_to_json(file_metadata.schema());
    let num_rows = file_metadata.num_rows();
    let row_group_count = reader.metadata().num_row_groups();
    let mut rows = Vec::new();
    let mut truncated = false;
    let iter = reader
        .get_row_iter(None)
        .map_err(|error| format!("Parquet rows: {error}"))?;
    for row in iter {
        if rows.len() >= MAX_ROWS {
            truncated = true;
            break;
        }
        let row = row.map_err(|error| format!("Parquet row: {error}"))?;
        rows.push(row_to_json(&row));
    }
    Ok(json!({
        "schema": schema,
        "num_rows": num_rows,
        "row_group_count": row_group_count,
        "rows": rows,
        "rows_truncated": truncated,
    }))
}

fn parquet_type_to_json(ty: &parquet::schema::types::Type) -> Value {
    let info = ty.get_basic_info();
    let mut object = Map::new();
    object.insert("name".to_string(), json!(info.name()));
    object.insert(
        "repetition".to_string(),
        if info.has_repetition() {
            json!(info.repetition().to_string())
        } else {
            Value::Null
        },
    );
    object.insert(
        "nullable".to_string(),
        Value::Bool(
            info.has_repetition() && info.repetition() == parquet::basic::Repetition::OPTIONAL,
        ),
    );
    object.insert(
        "converted_type".to_string(),
        json!(info.converted_type().to_string()),
    );
    object.insert(
        "logical_type".to_string(),
        info.logical_type_ref()
            .map(parquet_logical_type_to_json)
            .unwrap_or(Value::Null),
    );
    if info.has_id() {
        object.insert("id".to_string(), json!(info.id()));
    }
    match ty {
        parquet::schema::types::Type::PrimitiveType {
            physical_type,
            type_length,
            scale,
            precision,
            ..
        } => {
            object.insert("kind".to_string(), json!("primitive"));
            object.insert(
                "physical_type".to_string(),
                json!(physical_type.to_string()),
            );
            object.insert("type_length".to_string(), json!(type_length));
            object.insert("precision".to_string(), json!(precision));
            object.insert("scale".to_string(), json!(scale));
        }
        parquet::schema::types::Type::GroupType { fields, .. } => {
            object.insert("kind".to_string(), json!("group"));
            object.insert(
                "fields".to_string(),
                Value::Array(
                    fields
                        .iter()
                        .map(|field| parquet_type_to_json(field))
                        .collect(),
                ),
            );
        }
    }
    Value::Object(object)
}

fn parquet_logical_type_to_json(logical: &parquet::basic::LogicalType) -> Value {
    use parquet::basic::LogicalType;
    match logical {
        LogicalType::String => json!({"type": "STRING"}),
        LogicalType::Map => json!({"type": "MAP"}),
        LogicalType::List => json!({"type": "LIST"}),
        LogicalType::Enum => json!({"type": "ENUM"}),
        LogicalType::Decimal(decimal) => json!({
            "type": "DECIMAL",
            "scale": decimal.scale,
            "precision": decimal.precision,
        }),
        LogicalType::Date => json!({"type": "DATE"}),
        LogicalType::Time(time) => json!({
            "type": "TIME",
            "is_adjusted_to_utc": time.is_adjusted_to_u_t_c,
            "unit": format!("{:?}", time.unit),
        }),
        LogicalType::Timestamp(timestamp) => json!({
            "type": "TIMESTAMP",
            "is_adjusted_to_utc": timestamp.is_adjusted_to_u_t_c,
            "unit": format!("{:?}", timestamp.unit),
        }),
        LogicalType::Integer(integer) => json!({
            "type": "INTEGER",
            "bit_width": integer.bit_width,
            "is_signed": integer.is_signed,
        }),
        LogicalType::Unknown => json!({"type": "UNKNOWN"}),
        LogicalType::Json => json!({"type": "JSON"}),
        LogicalType::Bson => json!({"type": "BSON"}),
        LogicalType::Uuid => json!({"type": "UUID"}),
        LogicalType::Float16 => json!({"type": "FLOAT16"}),
        LogicalType::Variant(variant) => json!({
            "type": "VARIANT",
            "specification_version": variant.specification_version,
        }),
        LogicalType::Geometry(geometry) => json!({
            "type": "GEOMETRY",
            "crs": geometry.crs,
        }),
        LogicalType::Geography(geography) => json!({
            "type": "GEOGRAPHY",
            "crs": geography.crs,
            "algorithm": geography.algorithm.map(|algorithm| format!("{algorithm:?}")),
        }),
        LogicalType::File => json!({"type": "FILE"}),
        LogicalType::_Unknown { field_id } => json!({
            "type": "UNKNOWN_FIELD",
            "field_id": field_id,
        }),
    }
}

fn row_to_json(row: &Row) -> Value {
    let mut map = Map::new();
    for (name, field) in row.get_column_iter() {
        map.insert(name.clone(), field_to_json(field));
    }
    Value::Object(map)
}

fn field_to_json(field: &Field) -> Value {
    match field {
        Field::Null => Value::Null,
        Field::Bool(value) => Value::Bool(*value),
        Field::Byte(value) => json!(value),
        Field::Short(value) => json!(value),
        Field::Int(value) => json!(value),
        Field::Long(value) => json!(value),
        Field::UByte(value) => json!(value),
        Field::UShort(value) => json!(value),
        Field::UInt(value) => json!(value),
        Field::ULong(value) => json!(value),
        Field::Float16(value) => float_to_json(value.to_f64()),
        Field::Float(value) => float_to_json(f64::from(*value)),
        Field::Double(value) => float_to_json(*value),
        Field::Decimal(_) => Value::String(field.to_string()),
        Field::Str(value) => Value::String(value.clone()),
        Field::Bytes(value) => json!({"$bytes": BASE64.encode(value.data())}),
        Field::Date(value) => json!({"$date_days": value}),
        Field::TimeMillis(value) => json!({"$time_millis": value}),
        Field::TimeMicros(value) => json!({"$time_micros": value}),
        Field::TimestampMillis(value) => json!({"$timestamp_millis": value}),
        Field::TimestampMicros(value) => json!({"$timestamp_micros": value}),
        Field::Group(row) => row_to_json(row),
        Field::ListInternal(list) => {
            Value::Array(list.elements().iter().map(field_to_json).collect())
        }
        Field::MapInternal(map) => {
            let mut entries = map
                .entries()
                .iter()
                .map(|(key, value)| {
                    let key = field_to_json(key);
                    let value = field_to_json(value);
                    let key_order = key.to_string();
                    let value_order = value.to_string();
                    (key_order, value_order, json!({"key": key, "value": value}))
                })
                .collect::<Vec<_>>();
            entries.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
            Value::Array(entries.into_iter().map(|(_, _, entry)| entry).collect())
        }
    }
}

fn float_to_json(value: f64) -> Value {
    if let Some(number) = Number::from_f64(value) {
        Value::Number(number)
    } else if value.is_nan() {
        json!({"$float": "nan"})
    } else if value.is_sign_negative() {
        json!({"$float": "-inf"})
    } else {
        json!({"$float": "inf"})
    }
}

/// Parse an Avro container file into a JSON object containing the writer
/// schema and decoded records.
pub fn parse_avro(bytes: &[u8]) -> Result<Value, String> {
    let mut reader = apache_avro::Reader::new(bytes).map_err(|error| format!("Avro: {error}"))?;
    let writer_schema = reader.writer_schema().clone();
    let schema = serde_json::to_value(&writer_schema)
        .unwrap_or_else(|_| Value::String(format!("{writer_schema:?}")));
    let mut rows = Vec::new();
    let mut truncated = false;
    for value in reader.by_ref() {
        if rows.len() >= MAX_ROWS {
            truncated = true;
            break;
        }
        let value = value.map_err(|error| format!("Avro record: {error}"))?;
        let row = avro_value_to_json(&value, Some(&writer_schema))?;
        rows.push(row);
    }
    Ok(json!({
        "schema": schema,
        "rows": rows,
        "rows_truncated": truncated,
    }))
}

fn avro_value_to_json(value: &AvroValue, schema: Option<&AvroSchema>) -> Result<Value, String> {
    Ok(match value {
        AvroValue::Null => Value::Null,
        AvroValue::Boolean(value) => Value::Bool(*value),
        AvroValue::Int(value) => json!(value),
        AvroValue::Long(value) => json!(value),
        AvroValue::Float(value) => float_to_json(f64::from(*value)),
        AvroValue::Double(value) => float_to_json(*value),
        AvroValue::Bytes(bytes) => json!({"$bytes": BASE64.encode(bytes)}),
        AvroValue::String(value) => Value::String(value.clone()),
        AvroValue::Fixed(_size, bytes) => json!({"$bytes": BASE64.encode(bytes)}),
        AvroValue::Enum(_index, symbol) => Value::String(symbol.clone()),
        AvroValue::Union(index, inner) => {
            let variant_schema = match schema {
                Some(AvroSchema::Union(union)) => usize::try_from(*index)
                    .ok()
                    .and_then(|index| union.get_variant(index).ok()),
                _ => None,
            };
            avro_value_to_json(inner, variant_schema)?
        }
        AvroValue::Array(items) => {
            let item_schema = match schema {
                Some(AvroSchema::Array(array)) => Some(array.items.as_ref()),
                _ => None,
            };
            Value::Array(
                items
                    .iter()
                    .map(|item| avro_value_to_json(item, item_schema))
                    .collect::<Result<Vec<_>, _>>()?,
            )
        }
        AvroValue::Map(items) => {
            let value_schema = match schema {
                Some(AvroSchema::Map(map)) => Some(map.types.as_ref()),
                _ => None,
            };
            let mut entries = items.iter().collect::<Vec<_>>();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            let mut object = Map::new();
            for (key, item) in entries {
                object.insert(key.clone(), avro_value_to_json(item, value_schema)?);
            }
            Value::Object(object)
        }
        AvroValue::Record(fields) => {
            let record_schema = match schema {
                Some(AvroSchema::Record(record)) => Some(record),
                _ => None,
            };
            let mut object = Map::new();
            for (name, field_value) in fields {
                let field_schema = record_schema
                    .and_then(|record| record.fields.iter().find(|field| field.name == *name))
                    .map(|field| &field.schema);
                object.insert(name.clone(), avro_value_to_json(field_value, field_schema)?);
            }
            Value::Object(object)
        }
        AvroValue::Date(value) => json!({"$date_days": value}),
        AvroValue::Decimal(decimal) => {
            let bytes =
                <Vec<u8>>::try_from(decimal).map_err(|error| format!("Avro decimal: {error}"))?;
            match schema {
                Some(AvroSchema::Decimal(decimal_schema)) => {
                    Value::String(decimal_bytes_to_string(&bytes, decimal_schema.scale))
                }
                _ => {
                    let bytes = normalize_twos_complement(&bytes);
                    json!({"$bytes": BASE64.encode(bytes)})
                }
            }
        }
        AvroValue::BigDecimal(decimal) => Value::String(decimal.to_plain_string()),
        AvroValue::TimeMillis(value) => json!({"$time_millis": value}),
        AvroValue::TimeMicros(value) => json!({"$time_micros": value}),
        AvroValue::TimestampMillis(value) => json!({"$timestamp_millis": value}),
        AvroValue::TimestampMicros(value) => json!({"$timestamp_micros": value}),
        AvroValue::TimestampNanos(value) => json!({"$timestamp_nanos": value}),
        AvroValue::LocalTimestampMillis(value) => json!({"$local_timestamp_millis": value}),
        AvroValue::LocalTimestampMicros(value) => json!({"$local_timestamp_micros": value}),
        AvroValue::LocalTimestampNanos(value) => json!({"$local_timestamp_nanos": value}),
        AvroValue::Duration(duration) => json!({
            "$duration": {
                "months": u32::from(duration.months()),
                "days": u32::from(duration.days()),
                "millis": u32::from(duration.millis()),
            }
        }),
        AvroValue::Uuid(value) => Value::String(value.to_string()),
    })
}

fn normalize_twos_complement(bytes: &[u8]) -> &[u8] {
    let mut start = 0;
    while start + 1 < bytes.len()
        && ((bytes[start] == 0x00 && bytes[start + 1] & 0x80 == 0)
            || (bytes[start] == 0xff && bytes[start + 1] & 0x80 != 0))
    {
        start += 1;
    }
    &bytes[start..]
}

fn decimal_bytes_to_string(bytes: &[u8], scale: usize) -> String {
    let normalized = normalize_twos_complement(bytes);
    let negative = normalized.first().is_some_and(|byte| byte & 0x80 != 0);
    let mut magnitude = normalized.to_vec();
    if negative {
        for byte in &mut magnitude {
            *byte = !*byte;
        }
        let mut carry = 1u16;
        for byte in magnitude.iter_mut().rev() {
            let sum = u16::from(*byte) + carry;
            *byte = sum as u8;
            carry = sum >> 8;
            if carry == 0 {
                break;
            }
        }
    }

    // Convert the big-endian magnitude into base-10 limbs without adding a
    // big-integer dependency.
    let mut limbs: Vec<u32> = Vec::new();
    for &byte in &magnitude {
        let mut carry = u32::from(byte);
        for limb in &mut limbs {
            let value = *limb * 256 + carry;
            *limb = value % 1_000_000_000;
            carry = value / 1_000_000_000;
        }
        while carry > 0 {
            limbs.push(carry % 1_000_000_000);
            carry /= 1_000_000_000;
        }
    }

    let digits = if limbs.is_empty() {
        "0".to_string()
    } else {
        let mut digits = String::new();
        for (index, limb) in limbs.iter().rev().enumerate() {
            if index == 0 {
                digits.push_str(&limb.to_string());
            } else {
                digits.push_str(&format!("{limb:09}"));
            }
        }
        digits
    };
    let sign = if negative { "-" } else { "" };
    if scale == 0 {
        format!("{sign}{digits}")
    } else if digits.len() <= scale {
        format!("{sign}0.{}{digits}", "0".repeat(scale - digits.len()))
    } else {
        let split = digits.len() - scale;
        format!("{sign}{}.{}", &digits[..split], &digits[split..])
    }
}

/// Compare ORC metadata and stripe payloads without decoding every column.
///
/// ORC's footer and metadata are protobuf messages. They contain the schema,
/// row counts, stripe statistics and writer information; the stripe region
/// itself is hashed so row-data changes are still visible. This keeps the
/// implementation dependency-free and comfortably bounded for large files.
pub fn parse_orc(bytes: &[u8]) -> Result<Value, String> {
    if !bytes.starts_with(b"ORC") {
        return Err("ORC: missing ORC magic".to_string());
    }
    let postscript_length = *bytes.last().ok_or_else(|| "ORC: empty file".to_string())? as usize;
    let postscript_end = bytes
        .len()
        .checked_sub(1)
        .ok_or_else(|| "ORC: empty file".to_string())?;
    let postscript_start = postscript_end
        .checked_sub(postscript_length)
        .ok_or_else(|| "ORC: truncated postscript".to_string())?;
    if postscript_start < 3 {
        return Err("ORC: truncated postscript".to_string());
    }
    let postscript = parse_protobuf(&bytes[postscript_start..postscript_end])
        .map_err(|error| format!("ORC postscript: {error}"))?;
    if let Some(magic) = postscript.get("field_8000")
        && magic.as_str() != Some("ORC")
    {
        return Err("ORC: invalid postscript magic".to_string());
    }
    let compression = orc_u64(&postscript, "field_2", "compression")?.unwrap_or(0);
    let footer_length = orc_usize(&postscript, "field_1", "footer length")?
        .ok_or_else(|| "ORC: postscript has no footer length".to_string())?;
    let metadata_length = orc_usize(&postscript, "field_5", "metadata length")?
        .ok_or_else(|| "ORC: postscript has no metadata length".to_string())?;
    let stripe_statistics_length =
        orc_usize(&postscript, "field_7", "stripe statistics length")?.unwrap_or(0);
    let footer_start = postscript_start
        .checked_sub(footer_length)
        .ok_or_else(|| "ORC: footer length exceeds file".to_string())?;
    let metadata_start = footer_start
        .checked_sub(metadata_length)
        .ok_or_else(|| "ORC: metadata length exceeds file".to_string())?;
    let stripe_end = metadata_start
        .checked_sub(stripe_statistics_length)
        .ok_or_else(|| "ORC: stripe statistics length exceeds file".to_string())?;
    if stripe_end < 3 {
        return Err("ORC: stripe statistics length exceeds file".to_string());
    }
    let footer_bytes = decompress_orc(&bytes[footer_start..postscript_start], compression)?;
    let metadata_bytes = decompress_orc(&bytes[metadata_start..footer_start], compression)?;
    let footer = parse_protobuf(&footer_bytes).map_err(|error| format!("ORC footer: {error}"))?;
    let metadata =
        parse_protobuf(&metadata_bytes).map_err(|error| format!("ORC metadata: {error}"))?;
    let header_length = orc_usize(&footer, "field_1", "header length")?.unwrap_or(3);
    if header_length < 3 || header_length > stripe_end {
        return Err("ORC: invalid header length".to_string());
    }
    let stripe_region = &bytes[header_length..stripe_end];
    let stripe_hash = hex(&Sha256::digest(stripe_region));
    Ok(json!({
        "postscript": rename_fields(postscript, &[
            ("field_1", "footer_length"),
            ("field_2", "compression"),
            ("field_3", "compression_block_size"),
            ("field_4", "version"),
            ("field_5", "metadata_length"),
            ("field_6", "writer_version"),
            ("field_7", "stripe_statistics_length"),
            ("field_8000", "magic"),
        ]),
        "footer": rename_fields(footer, &[
            ("field_1", "header_length"),
            ("field_2", "content_length"),
            ("field_3", "stripes"),
            ("field_4", "types"),
            ("field_5", "metadata"),
            ("field_6", "number_of_rows"),
            ("field_7", "statistics"),
            ("field_8", "row_index_stride"),
            ("field_9", "writer"),
            ("field_10", "encryption"),
            ("field_11", "calendar"),
        ]),
        "metadata": rename_fields(metadata, &[
            ("field_1", "stripe_statistics"),
        ]),
        "compression_kind": compression,
        "stripe_region_bytes": stripe_region.len(),
        "stripe_region_sha256": stripe_hash,
        "file_size": bytes.len(),
    }))
}

fn orc_u64(value: &Value, key: &str, label: &str) -> Result<Option<u64>, String> {
    match value.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("ORC: invalid {label}")),
    }
}

fn orc_usize(value: &Value, key: &str, label: &str) -> Result<Option<usize>, String> {
    let Some(value) = orc_u64(value, key, label)? else {
        return Ok(None);
    };
    usize::try_from(value)
        .map(Some)
        .map_err(|_| format!("ORC: {label} exceeds address space"))
}

fn extend_orc_output(output: &mut Vec<u8>, data: &[u8]) -> Result<(), String> {
    let total = output
        .len()
        .checked_add(data.len())
        .ok_or_else(|| "ORC: decompressed metadata exceeds size limit".to_string())?;
    if total > MAX_ORC_DECOMPRESSED_BYTES {
        return Err("ORC: decompressed metadata exceeds size limit".to_string());
    }
    output.extend_from_slice(data);
    Ok(())
}

fn decompress_orc(data: &[u8], compression: u64) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    if compression == 0 {
        if data.len() > MAX_ORC_DECOMPRESSED_BYTES {
            return Err("ORC: decompressed metadata exceeds size limit".to_string());
        }
        return Ok(data.to_vec());
    }
    let mut output = Vec::new();
    let mut offset = 0usize;
    while offset < data.len() {
        if offset + 3 > data.len() {
            return Err("ORC: truncated compression header".to_string());
        }
        let header = u32::from(data[offset])
            | (u32::from(data[offset + 1]) << 8)
            | (u32::from(data[offset + 2]) << 16);
        offset += 3;
        let original = header & 1 != 0;
        let length = (header >> 1) as usize;
        let end = offset
            .checked_add(length)
            .ok_or_else(|| "ORC: truncated compression block".to_string())?;
        let block = data
            .get(offset..end)
            .ok_or_else(|| "ORC: truncated compression block".to_string())?;
        offset = end;
        if original {
            extend_orc_output(&mut output, block)?;
            continue;
        }
        match compression {
            1 => {
                let remaining = MAX_ORC_DECOMPRESSED_BYTES.saturating_sub(output.len());
                let mut decoded = Vec::new();
                let mut decoder = flate2::read::DeflateDecoder::new(block).take(
                    u64::try_from(remaining)
                        .unwrap_or(u64::MAX)
                        .saturating_add(1),
                );
                decoder
                    .read_to_end(&mut decoded)
                    .map_err(|error| format!("ORC zlib: {error}"))?;
                if decoded.len() > remaining {
                    return Err("ORC: decompressed metadata exceeds size limit".to_string());
                }
                extend_orc_output(&mut output, &decoded)?;
            }
            2 => {
                let expected = snap::raw::decompress_len(block)
                    .map_err(|error| format!("ORC snappy: {error}"))?;
                let remaining = MAX_ORC_DECOMPRESSED_BYTES.saturating_sub(output.len());
                if expected > remaining {
                    return Err("ORC: decompressed metadata exceeds size limit".to_string());
                }
                let decoded = snap::raw::Decoder::new()
                    .decompress_vec(block)
                    .map_err(|error| format!("ORC snappy: {error}"))?;
                extend_orc_output(&mut output, &decoded)?;
            }
            5 => {
                let remaining = MAX_ORC_DECOMPRESSED_BYTES.saturating_sub(output.len());
                let decoder = zstd::stream::read::Decoder::with_buffer(block)
                    .map_err(|error| format!("ORC zstd: {error}"))?;
                let mut decoded = Vec::new();
                let mut decoder = decoder.take(
                    u64::try_from(remaining)
                        .unwrap_or(u64::MAX)
                        .saturating_add(1),
                );
                decoder
                    .read_to_end(&mut decoded)
                    .map_err(|error| format!("ORC zstd: {error}"))?;
                if decoded.len() > remaining {
                    return Err("ORC: decompressed metadata exceeds size limit".to_string());
                }
                extend_orc_output(&mut output, &decoded)?;
            }
            other => return Err(format!("ORC: unsupported compression kind {other}")),
        }
    }
    Ok(output)
}

fn rename_fields(value: Value, mapping: &[(&str, &str)]) -> Value {
    let Value::Object(mut object) = value else {
        return value;
    };
    for (old, new) in mapping {
        if let Some(value) = object.remove(*old) {
            object.insert((*new).to_string(), value);
        }
    }
    Value::Object(object)
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

#[cfg(test)]
#[path = "../../tests/unit/diff/tabular.rs"]
mod tests;
