use apache_avro::schema::Schema as AvroSchema;
use apache_avro::types::Value as AvroValue;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::{Field, Row};
use serde_json::{Map, Number, Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

use crate::diff::serialization::parse_protobuf;
use crate::engine::ResourceBudget;

/// Default safety backstop for direct API callers that do not pass an engine
/// row/budget configuration. The comparison engine supplies a configurable row
/// limit derived from `max_table_rows` (`max(10_000, max_table_rows * 64)`) and
/// charges decoded rows against the shared expanded-byte budget.
const DEFAULT_TABULAR_MAX_ROWS: usize = 1_000_000;
const DEFAULT_TABULAR_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Upper bound for the decompressed ORC footer or metadata. These structures
/// are normally tiny; the limit keeps a small compressed file from expanding
/// into an unbounded allocation.
const MAX_ORC_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
/// Total decompressed bytes (footer, metadata, stripe statistics, stripe
/// footers and row-index streams) one ORC parse may produce.
const MAX_ORC_TOTAL_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
const MAX_ORC_TYPES: usize = 100_000;
const MAX_ORC_SUBTYPES_PER_TYPE: usize = 100_000;
const MAX_ORC_FIELD_NAMES_PER_TYPE: usize = 100_000;
const MAX_ORC_STRIPE_ENTRIES: usize = 4096;
const MAX_ORC_DETAIL_STRIPES: usize = 512;
const MAX_ORC_STREAMS_PER_STRIPE: usize = 100_000;
const MAX_ORC_ROW_INDEX_GROUPS_PER_STREAM: usize = 4096;
const MAX_ORC_TOTAL_ROW_INDEX_GROUPS: usize = 20_000;
const MAX_ORC_ROW_INDEX_POSITIONS: usize = 16_384;
const MAX_ORC_BUCKET_COUNTS: usize = 100_000;
/// Additional cap on data streams decompressed while decoding row samples.
/// Metadata/stripe-footer/row-index decompression has its own shared budget.
const MAX_ORC_TOTAL_DECODED_DATA_BYTES: usize = 64 * 1024 * 1024;
/// Cap for individual string/binary values materialized into decoded rows.
const MAX_ORC_SAMPLE_VALUE_BYTES: usize = 64 * 1024;
const MAX_ORC_DICTIONARY_ENTRIES: usize = 1_000_000;
const MAX_ORC_DECODED_COLUMNS: usize = 4096;
const MAX_ORC_BIGINT_VARINT_BYTES: usize = 64;
const MAX_ORC_DECIMAL_SCALE: usize = 1024;
/// Seconds from the Unix epoch to the ORC timestamp base 2015-01-01 UTC.
const ORC_TIMESTAMP_BASE_SECONDS: i64 = 1_420_070_400;

struct TabularRowBudget {
    budget: Option<Arc<ResourceBudget>>,
    local_remaining: u64,
}

impl TabularRowBudget {
    fn new(budget: Option<Arc<ResourceBudget>>, max_bytes: u64) -> Self {
        Self {
            budget,
            local_remaining: max_bytes,
        }
    }

    fn charge(&mut self, bytes: u64) -> bool {
        if let Some(budget) = &self.budget {
            budget.charge(bytes)
        } else if bytes <= self.local_remaining {
            self.local_remaining -= bytes;
            true
        } else {
            false
        }
    }
}

fn json_cost(value: &Value) -> u64 {
    match value {
        Value::Null => 4,
        Value::Bool(_) => 5,
        Value::Number(number) => number.to_string().len() as u64,
        Value::String(text) => (text.len() as u64).saturating_add(2),
        Value::Array(items) => items.iter().fold(2u64, |total, item| {
            total.saturating_add(json_cost(item)).saturating_add(1)
        }),
        Value::Object(object) => object.iter().fold(2u64, |total, (key, value)| {
            total
                .saturating_add(key.len() as u64)
                .saturating_add(4)
                .saturating_add(json_cost(value))
        }),
    }
}

/// Parse a Parquet file into a JSON object containing the schema and rows.
pub fn parse_parquet(bytes: &[u8]) -> Result<Value, String> {
    parse_parquet_bounded(
        bytes,
        DEFAULT_TABULAR_MAX_ROWS,
        DEFAULT_TABULAR_MAX_BYTES,
        None,
    )
}

pub(crate) fn parse_parquet_with_limits(
    bytes: &[u8],
    max_rows: usize,
    budget: Option<Arc<ResourceBudget>>,
) -> Result<Value, String> {
    parse_parquet_bounded(bytes, max_rows, u64::MAX, budget)
}

fn parse_parquet_bounded(
    bytes: &[u8],
    max_rows: usize,
    max_bytes: u64,
    budget: Option<Arc<ResourceBudget>>,
) -> Result<Value, String> {
    let reader = SerializedFileReader::new(bytes::Bytes::copy_from_slice(bytes))
        .map_err(|error| format!("Parquet: {error}"))?;
    let file_metadata = reader.metadata().file_metadata();
    let schema = parquet_type_to_json(file_metadata.schema());
    let num_rows = file_metadata.num_rows();
    let row_group_count = reader.metadata().num_row_groups();
    let mut rows = Vec::new();
    let mut truncated = false;
    let mut row_budget = TabularRowBudget::new(budget, max_bytes);
    let iter = reader
        .get_row_iter(None)
        .map_err(|error| format!("Parquet rows: {error}"))?;
    for row in iter {
        if rows.len() >= max_rows {
            truncated = true;
            break;
        }
        let row = row.map_err(|error| format!("Parquet row: {error}"))?;
        let row = row_to_json(&row);
        if !row_budget.charge(json_cost(&row)) {
            truncated = true;
            break;
        }
        rows.push(row);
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
    parse_avro_bounded(
        bytes,
        DEFAULT_TABULAR_MAX_ROWS,
        DEFAULT_TABULAR_MAX_BYTES,
        None,
    )
}

pub(crate) fn parse_avro_with_limits(
    bytes: &[u8],
    max_rows: usize,
    budget: Option<Arc<ResourceBudget>>,
) -> Result<Value, String> {
    parse_avro_bounded(bytes, max_rows, u64::MAX, budget)
}

fn parse_avro_bounded(
    bytes: &[u8],
    max_rows: usize,
    max_bytes: u64,
    budget: Option<Arc<ResourceBudget>>,
) -> Result<Value, String> {
    let mut reader = apache_avro::Reader::new(bytes).map_err(|error| format!("Avro: {error}"))?;
    let writer_schema = reader.writer_schema().clone();
    let schema = serde_json::to_value(&writer_schema)
        .unwrap_or_else(|_| Value::String(format!("{writer_schema:?}")));
    let mut rows = Vec::new();
    let mut truncated = false;
    let mut row_budget = TabularRowBudget::new(budget, max_bytes);
    for value in reader.by_ref() {
        if rows.len() >= max_rows {
            truncated = true;
            break;
        }
        let value = value.map_err(|error| format!("Avro record: {error}"))?;
        let row = avro_value_to_json(&value, Some(&writer_schema))?;
        if !row_budget.charge(json_cost(&row)) {
            truncated = true;
            break;
        }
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

/// Parse ORC metadata, column schemas, column/stripe statistics, stripe
/// indexes and a bounded sample of decoded flat primitive row values.
///
/// ORC's footer, metadata and stripe footers are protobuf messages. This
/// parser decodes their schema, statistics, streams/encodings and row-index
/// summaries with checked bounds. The stripe payload region is also hashed so
/// row-data changes remain visible. Flat primitive data streams are decoded
/// with bounded RLEv1/RLEv2/boolean/dictionary support; unsupported nested or
/// exotic encodings are reported in `decoded_columns` rather than failing the
/// parse. LZO-compressed data streams are likewise marked unsupported.
pub fn parse_orc(bytes: &[u8]) -> Result<Value, String> {
    parse_orc_bounded(
        bytes,
        DEFAULT_TABULAR_MAX_ROWS,
        DEFAULT_TABULAR_MAX_BYTES,
        None,
    )
}

/// Parse ORC with an explicit tabular row cap and shared expanded-byte budget,
/// matching the Parquet/Avro engine entry points.
pub(crate) fn parse_orc_with_limits(
    bytes: &[u8],
    max_rows: usize,
    budget: Option<Arc<ResourceBudget>>,
) -> Result<Value, String> {
    parse_orc_bounded(bytes, max_rows, u64::MAX, budget)
}

fn parse_orc_bounded(
    bytes: &[u8],
    max_rows: usize,
    max_bytes: u64,
    budget: Option<Arc<ResourceBudget>>,
) -> Result<Value, String> {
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
    let footer_raw = bytes
        .get(footer_start..postscript_start)
        .ok_or_else(|| "ORC: footer length exceeds file".to_string())?;
    let metadata_raw = bytes
        .get(metadata_start..footer_start)
        .ok_or_else(|| "ORC: metadata length exceeds file".to_string())?;
    let stripe_statistics_raw = bytes
        .get(stripe_end..metadata_start)
        .ok_or_else(|| "ORC: stripe statistics length exceeds file".to_string())?;
    let footer_bytes = decompress_orc(footer_raw, compression)?;
    let metadata_bytes = decompress_orc(metadata_raw, compression)?;
    let stripe_statistics_bytes = if stripe_statistics_length == 0 {
        Vec::new()
    } else {
        decompress_orc(stripe_statistics_raw, compression)?
    };
    let decompressed_total = footer_bytes
        .len()
        .checked_add(metadata_bytes.len())
        .and_then(|total| total.checked_add(stripe_statistics_bytes.len()))
        .ok_or_else(|| "ORC: decompressed metadata exceeds size limit".to_string())?;
    if decompressed_total > MAX_ORC_TOTAL_DECOMPRESSED_BYTES {
        return Err("ORC: decompressed metadata exceeds size limit".to_string());
    }
    let footer = parse_protobuf(&footer_bytes).map_err(|error| format!("ORC footer: {error}"))?;
    let metadata =
        parse_protobuf(&metadata_bytes).map_err(|error| format!("ORC metadata: {error}"))?;
    let footer_info = parse_orc_footer_semantics(&footer_bytes)
        .map_err(|error| format!("ORC footer: {error}"))?;
    let metadata_stripe_statistics = parse_orc_metadata_stripe_statistics(&metadata_bytes)
        .map_err(|error| format!("ORC metadata: {error}"))?;
    let tail_stripe_statistics = if stripe_statistics_bytes.is_empty() {
        Vec::new()
    } else {
        parse_orc_stripe_statistics_region(&stripe_statistics_bytes)
            .map_err(|error| format!("ORC stripe statistics: {error}"))?
    };
    let header_length_u64 = footer_info.header_length.unwrap_or(3);
    let header_length =
        usize::try_from(header_length_u64).map_err(|_| "ORC: invalid header length".to_string())?;
    if header_length < 3 || header_length > stripe_end {
        return Err("ORC: invalid header length".to_string());
    }
    validate_orc_types(&footer_info.types)?;
    let column_paths = orc_column_paths(&footer_info.types);
    let stripe_region = bytes
        .get(header_length..stripe_end)
        .ok_or_else(|| "ORC: invalid header length".to_string())?;
    let stripe_hash = hex(&Sha256::digest(stripe_region));
    let mut details_truncated = footer_info.stripes_truncated;
    let mut detail_budget = MAX_ORC_TOTAL_DECOMPRESSED_BYTES.saturating_sub(decompressed_total);
    let mut total_index_groups = 0usize;
    let mut decode_state = OrcDecodeState::new(
        &footer_info.types,
        &column_paths,
        max_rows,
        max_bytes,
        budget,
    );
    let mut stripes = Vec::with_capacity(footer_info.stripes.len());
    for (stripe_index, stripe_info) in footer_info.stripes.iter().enumerate() {
        let parse_details = stripe_index < MAX_ORC_DETAIL_STRIPES && detail_budget > 0;
        if stripe_index >= MAX_ORC_DETAIL_STRIPES
            || (!parse_details && stripe_index < MAX_ORC_DETAIL_STRIPES)
        {
            details_truncated = true;
        }
        let detail = parse_orc_stripe_details(
            bytes,
            stripe_info,
            stripe_index,
            header_length,
            stripe_end,
            compression,
            parse_details,
            &column_paths,
            &footer_info.types,
            &mut detail_budget,
            &mut total_index_groups,
            &mut decode_state,
        )?;
        if detail
            .get("details_truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            details_truncated = true;
        }
        stripes.push(detail);
    }
    let stripe_statistics = if !metadata_stripe_statistics.is_empty() {
        metadata_stripe_statistics
    } else {
        tail_stripe_statistics
    };
    let stripe_statistics_json: Vec<Value> = stripe_statistics
        .iter()
        .map(|stats| Value::Array(orc_stats_with_paths(stats.clone(), &column_paths)))
        .collect();
    let file_statistics = orc_stats_with_paths(footer_info.statistics, &column_paths);
    let types_json = orc_types_json(&footer_info.types);
    let columns_json = orc_columns_json(&footer_info.types, &column_paths);
    let decoded_row_count = decode_state.rows.len();
    let decoded_truncated = decode_state.truncated;
    let decoded_columns_json = decode_state.columns_json();
    let decoded_rows = decode_state.rows;
    let mut result = json!({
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
        "types": types_json,
        "columns": columns_json,
        "file_statistics": file_statistics,
        "stripe_statistics": stripe_statistics_json,
        "stripes": stripes,
        "details_truncated": details_truncated,
        "compression_kind": compression,
        "stripe_region_bytes": stripe_region.len(),
        "stripe_region_sha256": stripe_hash,
        "file_size": bytes.len(),
        "decoded_rows": decoded_rows,
        "decoded_row_count": decoded_row_count,
        "decoded_columns": decoded_columns_json,
        "decoded_rows_truncated": decoded_truncated,
        "rows_truncated": decoded_truncated,
    });
    if let Value::Object(object) = &mut result {
        if let Some(number_of_rows) = footer_info.number_of_rows {
            object.insert("number_of_rows".to_string(), json!(number_of_rows));
        }
        if let Some(row_index_stride) = footer_info.row_index_stride {
            object.insert("row_index_stride".to_string(), json!(row_index_stride));
        }
        if let Some(writer) = footer_info.writer {
            object.insert("writer".to_string(), writer);
        }
        if let Some(software_version) = footer_info.software_version {
            object.insert(
                "software_version".to_string(),
                Value::String(software_version),
            );
        }
        if let Some(content_length) = footer_info.content_length {
            object.insert("content_length".to_string(), json!(content_length));
        }
    }
    Ok(result)
}

#[derive(Debug, Default)]
struct OrcTypeInfo {
    kind_id: u32,
    kind: String,
    subtypes: Vec<u32>,
    field_names: Vec<String>,
    maximum_length: Option<u64>,
    precision: Option<u64>,
    scale: Option<u64>,
    attributes: Vec<(String, String)>,
}

#[derive(Debug)]
struct OrcStripeInfo {
    offset: u64,
    index_length: u64,
    data_length: u64,
    footer_length: u64,
    number_of_rows: Option<u64>,
}

#[derive(Debug, Default)]
struct OrcFooterInfo {
    header_length: Option<u64>,
    content_length: Option<u64>,
    number_of_rows: Option<u64>,
    row_index_stride: Option<u64>,
    writer: Option<Value>,
    software_version: Option<String>,
    stripes: Vec<OrcStripeInfo>,
    types: Vec<OrcTypeInfo>,
    statistics: Vec<Value>,
    stripes_truncated: bool,
}

struct OrcWire<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> OrcWire<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_varint(&mut self) -> Result<u64, String> {
        let mut value = 0u64;
        for index in 0..10u32 {
            let byte = *self
                .bytes
                .get(self.pos)
                .ok_or_else(|| "truncated varint".to_string())?;
            self.pos += 1;
            if index == 9 {
                if byte & 0x80 != 0 {
                    return Err("varint too long".to_string());
                }
                if byte > 1 {
                    return Err("varint overflow".to_string());
                }
            }
            value |= u64::from(byte & 0x7f) << (index * 7);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("varint too long".to_string())
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "length overflow".to_string())?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| "truncated field".to_string())?;
        self.pos = end;
        Ok(slice)
    }

    fn read_len_slice(&mut self) -> Result<&'a [u8], String> {
        let len =
            usize::try_from(self.read_varint()?).map_err(|_| "length overflow".to_string())?;
        self.take(len)
    }

    fn next_field(&mut self) -> Result<Option<(u64, u8)>, String> {
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        let key = self.read_varint()?;
        let field = key >> 3;
        let wire = (key & 7) as u8;
        if field == 0 {
            return Err("field number 0".to_string());
        }
        if field > ((1u64 << 29) - 1) {
            return Err(format!("field number {field} exceeds limit"));
        }
        Ok(Some((field, wire)))
    }

    fn skip(&mut self, wire: u8) -> Result<(), String> {
        match wire {
            0 => {
                self.read_varint()?;
            }
            1 => {
                self.take(8)?;
            }
            2 => {
                self.read_len_slice()?;
            }
            5 => {
                self.take(4)?;
            }
            other => return Err(format!("unsupported wire type {other}")),
        }
        Ok(())
    }

    fn varint_value(&mut self, wire: u8) -> Result<u64, String> {
        if wire != 0 {
            return Err(format!("expected varint wire type, got {wire}"));
        }
        self.read_varint()
    }

    fn bytes_value(&mut self, wire: u8) -> Result<&'a [u8], String> {
        if wire != 2 {
            return Err(format!("expected length-delimited wire type, got {wire}"));
        }
        self.read_len_slice()
    }

    fn string_value(&mut self, wire: u8) -> Result<String, String> {
        let bytes = self.bytes_value(wire)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    fn fixed64_value(&mut self, wire: u8) -> Result<u64, String> {
        if wire != 1 {
            return Err(format!("expected fixed64 wire type, got {wire}"));
        }
        let bytes = self.take(8)?;
        let array: [u8; 8] = bytes
            .try_into()
            .map_err(|_| "truncated fixed64".to_string())?;
        Ok(u64::from_le_bytes(array))
    }
}

fn zigzag_decode(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

fn zigzag_decode32(value: u64) -> Result<i64, String> {
    let value = u32::try_from(value).map_err(|_| "sint32 overflow".to_string())?;
    Ok(((value >> 1) as i32 ^ -((value & 1) as i32)) as i64)
}

fn orc_packed_varints(data: &[u8], max: usize, label: &str) -> Result<Vec<u64>, String> {
    let mut wire = OrcWire::new(data);
    let mut values = Vec::new();
    while wire.remaining() > 0 {
        if values.len() >= max {
            return Err(format!("{label} count exceeds limit"));
        }
        values.push(
            wire.read_varint()
                .map_err(|error| format!("{label}: {error}"))?,
        );
    }
    Ok(values)
}

fn orc_type_kind_name(kind: u32) -> String {
    match kind {
        0 => "BOOLEAN".to_string(),
        1 => "BYTE".to_string(),
        2 => "SHORT".to_string(),
        3 => "INT".to_string(),
        4 => "LONG".to_string(),
        5 => "FLOAT".to_string(),
        6 => "DOUBLE".to_string(),
        7 => "STRING".to_string(),
        8 => "BINARY".to_string(),
        9 => "TIMESTAMP".to_string(),
        10 => "LIST".to_string(),
        11 => "MAP".to_string(),
        12 => "STRUCT".to_string(),
        13 => "UNION".to_string(),
        14 => "DECIMAL".to_string(),
        15 => "DATE".to_string(),
        16 => "VARCHAR".to_string(),
        17 => "CHAR".to_string(),
        18 => "TIMESTAMP_INSTANT".to_string(),
        other => format!("UNKNOWN_{other}"),
    }
}

fn orc_stream_kind_name(kind: u32) -> String {
    match kind {
        0 => "PRESENT".to_string(),
        1 => "DATA".to_string(),
        2 => "LENGTH".to_string(),
        3 => "DICTIONARY_DATA".to_string(),
        4 => "DICTIONARY_COUNT".to_string(),
        5 => "SECONDARY".to_string(),
        6 => "ROW_INDEX".to_string(),
        7 => "BLOOM_FILTER".to_string(),
        8 => "BLOOM_FILTER_UTF8".to_string(),
        9 => "ENCRYPTED_INDEX".to_string(),
        10 => "ENCRYPTED_DATA".to_string(),
        100 => "STRIPE_STATISTICS".to_string(),
        101 => "FILE_STATISTICS".to_string(),
        other => format!("UNKNOWN_{other}"),
    }
}

fn orc_encoding_kind_name(kind: u32) -> String {
    match kind {
        0 => "DIRECT".to_string(),
        1 => "DICTIONARY".to_string(),
        2 => "DIRECT_V2".to_string(),
        3 => "DICTIONARY_V2".to_string(),
        other => format!("UNKNOWN_{other}"),
    }
}

fn orc_is_index_stream(kind: u32) -> bool {
    (6..=9).contains(&kind)
}

fn parse_orc_string_pair(bytes: &[u8]) -> Result<(String, String), String> {
    let mut wire = OrcWire::new(bytes);
    let mut key = String::new();
    let mut value = String::new();
    while let Some((field, field_wire)) = wire
        .next_field()
        .map_err(|error| format!("string pair: {error}"))?
    {
        match field {
            1 => key = wire.string_value(field_wire)?,
            2 => value = wire.string_value(field_wire)?,
            _ => wire.skip(field_wire)?,
        }
    }
    Ok((key, value))
}

fn parse_orc_type(bytes: &[u8]) -> Result<OrcTypeInfo, String> {
    let mut wire = OrcWire::new(bytes);
    let mut info = OrcTypeInfo::default();
    let mut kind_id = 0u32;
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1 => {
                kind_id = u32::try_from(wire.varint_value(field_wire)?)
                    .map_err(|_| "type kind overflow".to_string())?;
            }
            2 => match field_wire {
                0 => {
                    if info.subtypes.len() >= MAX_ORC_SUBTYPES_PER_TYPE {
                        return Err("type subtypes exceed limit".to_string());
                    }
                    let value = wire.read_varint()?;
                    info.subtypes
                        .push(u32::try_from(value).map_err(|_| "subtype overflow".to_string())?);
                }
                2 => {
                    let packed = wire.bytes_value(field_wire)?;
                    let remaining = MAX_ORC_SUBTYPES_PER_TYPE.saturating_sub(info.subtypes.len());
                    let values = orc_packed_varints(packed, remaining, "type subtypes")?;
                    for value in values {
                        info.subtypes.push(
                            u32::try_from(value).map_err(|_| "subtype overflow".to_string())?,
                        );
                    }
                }
                other => return Err(format!("invalid subtype wire type {other}")),
            },
            3 => {
                if info.field_names.len() >= MAX_ORC_FIELD_NAMES_PER_TYPE {
                    return Err("type field names exceed limit".to_string());
                }
                info.field_names.push(wire.string_value(field_wire)?);
            }
            4 => {
                info.maximum_length = Some(wire.varint_value(field_wire)?);
            }
            5 => {
                info.precision = Some(wire.varint_value(field_wire)?);
            }
            6 => {
                info.scale = Some(wire.varint_value(field_wire)?);
            }
            7 => {
                if info.attributes.len() >= MAX_ORC_TYPES {
                    return Err("type attributes exceed limit".to_string());
                }
                let pair = wire.bytes_value(field_wire)?;
                info.attributes.push(
                    parse_orc_string_pair(pair)
                        .map_err(|error| format!("type attribute: {error}"))?,
                );
            }
            _ => wire.skip(field_wire)?,
        }
    }
    info.kind_id = kind_id;
    info.kind = orc_type_kind_name(kind_id);
    Ok(info)
}

fn parse_orc_stripe_info(bytes: &[u8]) -> Result<OrcStripeInfo, String> {
    let mut wire = OrcWire::new(bytes);
    let mut offset = None;
    let mut index_length = None;
    let mut data_length = None;
    let mut footer_length = None;
    let mut number_of_rows = None;
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1 => offset = Some(wire.varint_value(field_wire)?),
            2 => index_length = Some(wire.varint_value(field_wire)?),
            3 => data_length = Some(wire.varint_value(field_wire)?),
            4 => footer_length = Some(wire.varint_value(field_wire)?),
            5 => number_of_rows = Some(wire.varint_value(field_wire)?),
            _ => wire.skip(field_wire)?,
        }
    }
    Ok(OrcStripeInfo {
        offset: offset.ok_or_else(|| "incomplete stripe offset".to_string())?,
        index_length: index_length.ok_or_else(|| "incomplete stripe index length".to_string())?,
        data_length: data_length.ok_or_else(|| "incomplete stripe data length".to_string())?,
        footer_length: footer_length
            .ok_or_else(|| "incomplete stripe footer length".to_string())?,
        number_of_rows,
    })
}

fn parse_orc_footer_semantics(bytes: &[u8]) -> Result<OrcFooterInfo, String> {
    let mut wire = OrcWire::new(bytes);
    let mut info = OrcFooterInfo::default();
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1 => info.header_length = Some(wire.varint_value(field_wire)?),
            2 => info.content_length = Some(wire.varint_value(field_wire)?),
            3 => {
                let bytes = wire.bytes_value(field_wire)?;
                if info.stripes.len() >= MAX_ORC_STRIPE_ENTRIES {
                    info.stripes_truncated = true;
                    continue;
                }
                info.stripes.push(
                    parse_orc_stripe_info(bytes)
                        .map_err(|error| format!("stripe {}: {error}", info.stripes.len()))?,
                );
            }
            4 => {
                let bytes = wire.bytes_value(field_wire)?;
                if info.types.len() >= MAX_ORC_TYPES {
                    return Err("ORC: schema type count exceeds limit".to_string());
                }
                info.types
                    .push(parse_orc_type(bytes).map_err(|error| format!("type: {error}"))?);
            }
            6 => info.number_of_rows = Some(wire.varint_value(field_wire)?),
            7 => {
                let bytes = wire.bytes_value(field_wire)?;
                if info.statistics.len() >= MAX_ORC_TYPES {
                    return Err("ORC: column statistics count exceeds limit".to_string());
                }
                info.statistics.push(
                    parse_orc_column_statistics(bytes)
                        .map_err(|error| format!("statistics: {error}"))?,
                );
            }
            8 => info.row_index_stride = Some(wire.varint_value(field_wire)?),
            9 => match field_wire {
                0 => info.writer = Some(json!(wire.read_varint()?)),
                2 => info.writer = Some(Value::String(wire.string_value(field_wire)?)),
                other => return Err(format!("invalid writer wire type {other}")),
            },
            12 => info.software_version = Some(wire.string_value(field_wire)?),
            _ => wire.skip(field_wire)?,
        }
    }
    Ok(info)
}

fn parse_orc_integer_statistics(bytes: &[u8]) -> Result<Value, String> {
    let mut wire = OrcWire::new(bytes);
    let mut object = Map::new();
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1..=3 => {
                let key = match field {
                    1 => "minimum",
                    2 => "maximum",
                    _ => "sum",
                };
                object.insert(
                    key.to_string(),
                    json!(zigzag_decode(wire.varint_value(field_wire)?)),
                );
            }
            _ => wire.skip(field_wire)?,
        }
    }
    Ok(Value::Object(object))
}

fn parse_orc_double_statistics(bytes: &[u8]) -> Result<Value, String> {
    let mut wire = OrcWire::new(bytes);
    let mut object = Map::new();
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1..=3 => {
                let key = match field {
                    1 => "minimum",
                    2 => "maximum",
                    _ => "sum",
                };
                let raw = wire.fixed64_value(field_wire)?;
                object.insert(key.to_string(), float_to_json(f64::from_bits(raw)));
            }
            _ => wire.skip(field_wire)?,
        }
    }
    Ok(Value::Object(object))
}

fn parse_orc_string_statistics(bytes: &[u8]) -> Result<Value, String> {
    let mut wire = OrcWire::new(bytes);
    let mut object = Map::new();
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1 => {
                object.insert(
                    "minimum".to_string(),
                    Value::String(wire.string_value(field_wire)?),
                );
            }
            2 => {
                object.insert(
                    "maximum".to_string(),
                    Value::String(wire.string_value(field_wire)?),
                );
            }
            3 => {
                object.insert(
                    "sum".to_string(),
                    json!(zigzag_decode(wire.varint_value(field_wire)?)),
                );
            }
            4 => {
                object.insert(
                    "lower_bound".to_string(),
                    Value::String(wire.string_value(field_wire)?),
                );
            }
            5 => {
                object.insert(
                    "upper_bound".to_string(),
                    Value::String(wire.string_value(field_wire)?),
                );
            }
            _ => wire.skip(field_wire)?,
        }
    }
    Ok(Value::Object(object))
}

fn parse_orc_bucket_statistics(bytes: &[u8]) -> Result<Value, String> {
    let mut wire = OrcWire::new(bytes);
    let mut counts = Vec::new();
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1 => match field_wire {
                0 => {
                    if counts.len() >= MAX_ORC_BUCKET_COUNTS {
                        return Err("bucket count exceeds limit".to_string());
                    }
                    counts.push(wire.read_varint()?);
                }
                2 => {
                    let packed = wire.bytes_value(field_wire)?;
                    let remaining = MAX_ORC_BUCKET_COUNTS.saturating_sub(counts.len());
                    counts.extend(orc_packed_varints(packed, remaining, "bucket counts")?);
                }
                other => return Err(format!("invalid bucket wire type {other}")),
            },
            _ => wire.skip(field_wire)?,
        }
    }
    Ok(json!({ "counts": counts }))
}

fn parse_orc_decimal_statistics(bytes: &[u8]) -> Result<Value, String> {
    let mut wire = OrcWire::new(bytes);
    let mut object = Map::new();
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1 => {
                object.insert(
                    "minimum".to_string(),
                    Value::String(wire.string_value(field_wire)?),
                );
            }
            2 => {
                object.insert(
                    "maximum".to_string(),
                    Value::String(wire.string_value(field_wire)?),
                );
            }
            3 => {
                object.insert(
                    "sum".to_string(),
                    Value::String(wire.string_value(field_wire)?),
                );
            }
            _ => wire.skip(field_wire)?,
        }
    }
    Ok(Value::Object(object))
}

fn parse_orc_date_statistics(bytes: &[u8]) -> Result<Value, String> {
    let mut wire = OrcWire::new(bytes);
    let mut object = Map::new();
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1 | 2 => {
                let key = if field == 1 { "minimum" } else { "maximum" };
                object.insert(
                    key.to_string(),
                    json!(zigzag_decode32(wire.varint_value(field_wire)?)?),
                );
            }
            _ => wire.skip(field_wire)?,
        }
    }
    Ok(Value::Object(object))
}

fn parse_orc_binary_statistics(bytes: &[u8]) -> Result<Value, String> {
    let mut wire = OrcWire::new(bytes);
    let mut object = Map::new();
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1 => {
                object.insert(
                    "sum".to_string(),
                    json!(zigzag_decode(wire.varint_value(field_wire)?)),
                );
            }
            _ => wire.skip(field_wire)?,
        }
    }
    Ok(Value::Object(object))
}

fn parse_orc_timestamp_statistics(bytes: &[u8]) -> Result<Value, String> {
    let mut wire = OrcWire::new(bytes);
    let mut object = Map::new();
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1..=6 => {
                let key = match field {
                    1 => "minimum",
                    2 => "maximum",
                    3 => "minimum_utc",
                    4 => "maximum_utc",
                    5 => "minimum_nanos",
                    _ => "maximum_nanos",
                };
                object.insert(
                    key.to_string(),
                    json!(zigzag_decode(wire.varint_value(field_wire)?)),
                );
            }
            _ => wire.skip(field_wire)?,
        }
    }
    Ok(Value::Object(object))
}

fn parse_orc_collection_statistics(bytes: &[u8]) -> Result<Value, String> {
    let mut wire = OrcWire::new(bytes);
    let mut object = Map::new();
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1..=3 => {
                let key = match field {
                    1 => "minimum_children",
                    2 => "maximum_children",
                    _ => "total_children",
                };
                object.insert(key.to_string(), json!(wire.varint_value(field_wire)?));
            }
            _ => wire.skip(field_wire)?,
        }
    }
    Ok(Value::Object(object))
}

fn parse_orc_column_statistics(bytes: &[u8]) -> Result<Value, String> {
    let mut wire = OrcWire::new(bytes);
    let mut object = Map::new();
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1 => {
                object.insert(
                    "number_of_values".to_string(),
                    json!(wire.varint_value(field_wire)?),
                );
            }
            2 => {
                let bytes = wire.bytes_value(field_wire)?;
                object.insert(
                    "integer_statistics".to_string(),
                    parse_orc_integer_statistics(bytes)
                        .map_err(|error| format!("integer statistics: {error}"))?,
                );
            }
            3 => {
                let bytes = wire.bytes_value(field_wire)?;
                object.insert(
                    "double_statistics".to_string(),
                    parse_orc_double_statistics(bytes)
                        .map_err(|error| format!("double statistics: {error}"))?,
                );
            }
            4 => {
                let bytes = wire.bytes_value(field_wire)?;
                object.insert(
                    "string_statistics".to_string(),
                    parse_orc_string_statistics(bytes)
                        .map_err(|error| format!("string statistics: {error}"))?,
                );
            }
            5 => {
                let bytes = wire.bytes_value(field_wire)?;
                object.insert(
                    "bucket_statistics".to_string(),
                    parse_orc_bucket_statistics(bytes)
                        .map_err(|error| format!("bucket statistics: {error}"))?,
                );
            }
            6 => {
                let bytes = wire.bytes_value(field_wire)?;
                object.insert(
                    "decimal_statistics".to_string(),
                    parse_orc_decimal_statistics(bytes)
                        .map_err(|error| format!("decimal statistics: {error}"))?,
                );
            }
            7 => {
                let bytes = wire.bytes_value(field_wire)?;
                object.insert(
                    "date_statistics".to_string(),
                    parse_orc_date_statistics(bytes)
                        .map_err(|error| format!("date statistics: {error}"))?,
                );
            }
            8 => {
                let bytes = wire.bytes_value(field_wire)?;
                object.insert(
                    "binary_statistics".to_string(),
                    parse_orc_binary_statistics(bytes)
                        .map_err(|error| format!("binary statistics: {error}"))?,
                );
            }
            9 => {
                let bytes = wire.bytes_value(field_wire)?;
                object.insert(
                    "timestamp_statistics".to_string(),
                    parse_orc_timestamp_statistics(bytes)
                        .map_err(|error| format!("timestamp statistics: {error}"))?,
                );
            }
            10 => {
                object.insert(
                    "has_null".to_string(),
                    Value::Bool(wire.varint_value(field_wire)? != 0),
                );
            }
            11 => {
                object.insert(
                    "bytes_on_disk".to_string(),
                    json!(wire.varint_value(field_wire)?),
                );
            }
            12 => {
                let bytes = wire.bytes_value(field_wire)?;
                object.insert(
                    "collection_statistics".to_string(),
                    parse_orc_collection_statistics(bytes)
                        .map_err(|error| format!("collection statistics: {error}"))?,
                );
            }
            _ => wire.skip(field_wire)?,
        }
    }
    Ok(Value::Object(object))
}

fn parse_orc_stripe_statistics(bytes: &[u8]) -> Result<Vec<Value>, String> {
    let mut wire = OrcWire::new(bytes);
    let mut stats = Vec::new();
    while let Some((field, field_wire)) = wire.next_field()? {
        if field == 1 {
            let sub = wire.bytes_value(field_wire)?;
            if stats.len() >= MAX_ORC_TYPES {
                return Err("column statistics count exceeds limit".to_string());
            }
            stats.push(
                parse_orc_column_statistics(sub)
                    .map_err(|error| format!("column statistics: {error}"))?,
            );
        } else {
            wire.skip(field_wire)?;
        }
    }
    Ok(stats)
}

fn parse_orc_metadata_stripe_statistics(bytes: &[u8]) -> Result<Vec<Vec<Value>>, String> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let mut wire = OrcWire::new(bytes);
    let mut stripes = Vec::new();
    while let Some((field, field_wire)) = wire.next_field()? {
        if field == 1 {
            let sub = wire.bytes_value(field_wire)?;
            if stripes.len() >= MAX_ORC_STRIPE_ENTRIES {
                return Err("stripe statistics count exceeds limit".to_string());
            }
            stripes.push(
                parse_orc_stripe_statistics(sub)
                    .map_err(|error| format!("stripe statistics: {error}"))?,
            );
        } else {
            wire.skip(field_wire)?;
        }
    }
    Ok(stripes)
}

fn parse_orc_stripe_statistics_region(bytes: &[u8]) -> Result<Vec<Vec<Value>>, String> {
    match parse_orc_metadata_stripe_statistics(bytes) {
        Ok(stripes) => Ok(stripes),
        Err(metadata_error) => match parse_orc_stripe_statistics(bytes) {
            Ok(stats) => Ok(vec![stats]),
            Err(direct_error) => Err(format!(
                "{metadata_error}; direct stripe statistics: {direct_error}"
            )),
        },
    }
}

fn validate_orc_types(types: &[OrcTypeInfo]) -> Result<(), String> {
    for (index, ty) in types.iter().enumerate() {
        for subtype in &ty.subtypes {
            let child = usize::try_from(*subtype)
                .map_err(|_| "ORC: type subtype exceeds address space".to_string())?;
            if child >= types.len() {
                return Err(format!(
                    "ORC: type {index} references out-of-range subtype {child}"
                ));
            }
        }
    }
    Ok(())
}

fn orc_column_paths(types: &[OrcTypeInfo]) -> Vec<Option<String>> {
    let mut paths = vec![None; types.len()];
    if types.is_empty() {
        return paths;
    }
    let mut stack = vec![(0usize, "$".to_string(), 0usize)];
    while let Some((index, path, depth)) = stack.pop() {
        let Some(ty) = types.get(index) else {
            continue;
        };
        if depth > 256 || paths[index].is_some() {
            continue;
        }
        paths[index] = Some(path.clone());
        for (position, subtype) in ty.subtypes.iter().enumerate().rev() {
            let Ok(child) = usize::try_from(*subtype) else {
                continue;
            };
            let segment = if ty.kind_id == 12 {
                ty.field_names
                    .get(position)
                    .cloned()
                    .unwrap_or_else(|| format!("field{}", position + 1))
            } else if ty.kind_id == 10 {
                "item".to_string()
            } else if ty.kind_id == 11 {
                match position {
                    0 => "key".to_string(),
                    1 => "value".to_string(),
                    other => format!("value{other}"),
                }
            } else if ty.kind_id == 13 {
                format!("union{position}")
            } else {
                format!("field{}", position + 1)
            };
            let child_path = if ty.kind_id == 10 {
                format!("{path}[]")
            } else {
                format!("{path}.{segment}")
            };
            stack.push((child, child_path, depth + 1));
        }
    }
    paths
}

fn orc_types_json(types: &[OrcTypeInfo]) -> Value {
    Value::Array(
        types
            .iter()
            .enumerate()
            .map(|(index, ty)| {
                let mut object = Map::new();
                object.insert("id".to_string(), json!(index));
                object.insert("kind".to_string(), Value::String(ty.kind.clone()));
                object.insert("kind_id".to_string(), json!(ty.kind_id));
                object.insert("subtypes".to_string(), json!(ty.subtypes));
                object.insert("field_names".to_string(), json!(ty.field_names));
                if let Some(value) = ty.maximum_length {
                    object.insert("maximum_length".to_string(), json!(value));
                }
                if let Some(value) = ty.precision {
                    object.insert("precision".to_string(), json!(value));
                }
                if let Some(value) = ty.scale {
                    object.insert("scale".to_string(), json!(value));
                }
                if !ty.attributes.is_empty() {
                    object.insert(
                        "attributes".to_string(),
                        Value::Array(
                            ty.attributes
                                .iter()
                                .map(|(key, value)| json!({"key": key, "value": value}))
                                .collect(),
                        ),
                    );
                }
                Value::Object(object)
            })
            .collect(),
    )
}

fn orc_columns_json(types: &[OrcTypeInfo], paths: &[Option<String>]) -> Value {
    Value::Array(
        types
            .iter()
            .enumerate()
            .map(|(index, ty)| {
                json!({
                    "index": index,
                    "path": paths.get(index).cloned().flatten(),
                    "kind": ty.kind,
                    "kind_id": ty.kind_id,
                })
            })
            .collect(),
    )
}

fn orc_stats_with_paths(stats: Vec<Value>, paths: &[Option<String>]) -> Vec<Value> {
    stats
        .into_iter()
        .enumerate()
        .map(|(index, stat)| {
            let mut object = match stat {
                Value::Object(object) => object,
                other => {
                    let mut object = Map::new();
                    object.insert("value".to_string(), other);
                    object
                }
            };
            object.insert("type_index".to_string(), json!(index));
            object.insert(
                "path".to_string(),
                match paths.get(index).cloned().flatten() {
                    Some(path) => Value::String(path),
                    None => Value::Null,
                },
            );
            Value::Object(object)
        })
        .collect()
}

fn parse_orc_stream_descriptor(bytes: &[u8]) -> Result<(u32, u64, u64), String> {
    let mut wire = OrcWire::new(bytes);
    let mut kind = None;
    let mut column = None;
    let mut length = None;
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1 => {
                kind = Some(
                    u32::try_from(wire.varint_value(field_wire)?)
                        .map_err(|_| "stream kind overflow".to_string())?,
                );
            }
            2 => column = Some(wire.varint_value(field_wire)?),
            3 => length = Some(wire.varint_value(field_wire)?),
            _ => wire.skip(field_wire)?,
        }
    }
    Ok((
        kind.ok_or_else(|| "stream has no kind".to_string())?,
        column.ok_or_else(|| "stream has no column".to_string())?,
        length.ok_or_else(|| "stream has no length".to_string())?,
    ))
}

type OrcEncodingInfo = (u32, Option<u64>);

struct OrcStripeFooterData {
    streams: Vec<OrcStream>,
    encodings: Vec<OrcEncodingInfo>,
    writer_timezone: Option<String>,
}

fn parse_orc_column_encoding(bytes: &[u8]) -> Result<OrcEncodingInfo, String> {
    let mut wire = OrcWire::new(bytes);
    let mut kind = None;
    let mut dictionary_size = None;
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1 => {
                kind = Some(
                    u32::try_from(wire.varint_value(field_wire)?)
                        .map_err(|_| "encoding kind overflow".to_string())?,
                );
            }
            2 => dictionary_size = Some(wire.varint_value(field_wire)?),
            _ => wire.skip(field_wire)?,
        }
    }
    Ok((
        kind.ok_or_else(|| "column encoding has no kind".to_string())?,
        dictionary_size,
    ))
}

struct OrcStream {
    kind_id: u32,
    column: u64,
    length: u64,
    offset: usize,
    section: &'static str,
}

fn parse_orc_stripe_footer(bytes: &[u8]) -> Result<OrcStripeFooterData, String> {
    let mut wire = OrcWire::new(bytes);
    let mut streams = Vec::new();
    let mut encodings = Vec::new();
    let mut writer_timezone = None;
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1 => {
                let sub = wire.bytes_value(field_wire)?;
                if streams.len() >= MAX_ORC_STREAMS_PER_STRIPE {
                    return Err("stripe footer stream count exceeds limit".to_string());
                }
                let (kind_id, column, length) = parse_orc_stream_descriptor(sub)?;
                streams.push(OrcStream {
                    kind_id,
                    column,
                    length,
                    offset: 0,
                    section: "data",
                });
            }
            2 => {
                let sub = wire.bytes_value(field_wire)?;
                if encodings.len() >= MAX_ORC_TYPES {
                    return Err("stripe footer encoding count exceeds limit".to_string());
                }
                encodings.push(parse_orc_column_encoding(sub)?);
            }
            3 => writer_timezone = Some(wire.string_value(field_wire)?),
            _ => wire.skip(field_wire)?,
        }
    }
    Ok(OrcStripeFooterData {
        streams,
        encodings,
        writer_timezone,
    })
}

fn parse_orc_row_index_entry(bytes: &[u8]) -> Result<Value, String> {
    let mut wire = OrcWire::new(bytes);
    let mut positions = Vec::new();
    let mut statistics = None;
    while let Some((field, field_wire)) = wire.next_field()? {
        match field {
            1 => match field_wire {
                0 => {
                    if positions.len() >= MAX_ORC_ROW_INDEX_POSITIONS {
                        return Err("row index positions exceed limit".to_string());
                    }
                    positions.push(wire.read_varint()?);
                }
                2 => {
                    let packed = wire.bytes_value(field_wire)?;
                    let remaining = MAX_ORC_ROW_INDEX_POSITIONS.saturating_sub(positions.len());
                    positions.extend(orc_packed_varints(
                        packed,
                        remaining,
                        "row index positions",
                    )?);
                }
                other => return Err(format!("invalid row index position wire type {other}")),
            },
            2 => {
                let sub = wire.bytes_value(field_wire)?;
                statistics = Some(
                    parse_orc_column_statistics(sub)
                        .map_err(|error| format!("row index statistics: {error}"))?,
                );
            }
            _ => wire.skip(field_wire)?,
        }
    }
    let mut object = Map::new();
    object.insert("positions".to_string(), json!(positions));
    if let Some(statistics) = statistics {
        object.insert("statistics".to_string(), statistics);
    }
    Ok(Value::Object(object))
}

fn parse_orc_row_index(bytes: &[u8], max_groups: usize) -> Result<(Value, bool, usize), String> {
    let mut wire = OrcWire::new(bytes);
    let mut groups = Vec::new();
    let mut truncated = false;
    while let Some((field, field_wire)) = wire.next_field()? {
        if field == 1 {
            let sub = wire.bytes_value(field_wire)?;
            if groups.len() >= max_groups {
                truncated = true;
                continue;
            }
            groups.push(
                parse_orc_row_index_entry(sub)
                    .map_err(|error| format!("row index entry: {error}"))?,
            );
        } else {
            wire.skip(field_wire)?;
        }
    }
    let count = groups.len();
    let value = json!({
        "groups": groups,
        "groups_truncated": truncated,
    });
    Ok((value, truncated, count))
}

#[allow(clippy::too_many_arguments)]
fn parse_orc_stripe_details(
    bytes: &[u8],
    stripe: &OrcStripeInfo,
    stripe_index: usize,
    header_length: usize,
    stripe_end: usize,
    compression: u64,
    parse_details: bool,
    column_paths: &[Option<String>],
    types: &[OrcTypeInfo],
    decompressed_budget: &mut usize,
    total_index_groups: &mut usize,
    decode_state: &mut OrcDecodeState,
) -> Result<Value, String> {
    let stripe_start = usize::try_from(stripe.offset)
        .map_err(|_| format!("ORC: stripe {stripe_index} offset exceeds address space"))?;
    let index_length = usize::try_from(stripe.index_length)
        .map_err(|_| format!("ORC: stripe {stripe_index} index length exceeds address space"))?;
    let data_length = usize::try_from(stripe.data_length)
        .map_err(|_| format!("ORC: stripe {stripe_index} data length exceeds address space"))?;
    let footer_length = usize::try_from(stripe.footer_length)
        .map_err(|_| format!("ORC: stripe {stripe_index} footer length exceeds address space"))?;
    if stripe_start < header_length {
        return Err(format!("ORC: stripe {stripe_index} overlaps the header"));
    }
    let index_end = stripe_start
        .checked_add(index_length)
        .ok_or_else(|| format!("ORC: stripe {stripe_index} index range overflow"))?;
    let data_end = index_end
        .checked_add(data_length)
        .ok_or_else(|| format!("ORC: stripe {stripe_index} data range overflow"))?;
    let footer_end = data_end
        .checked_add(footer_length)
        .ok_or_else(|| format!("ORC: stripe {stripe_index} footer range overflow"))?;
    if footer_end > stripe_end {
        return Err(format!(
            "ORC: stripe {stripe_index} exceeds the stripe region"
        ));
    }
    let mut object = Map::new();
    object.insert("index".to_string(), json!(stripe_index));
    object.insert("offset".to_string(), json!(stripe.offset));
    object.insert("index_length".to_string(), json!(stripe.index_length));
    object.insert("data_length".to_string(), json!(stripe.data_length));
    object.insert("footer_length".to_string(), json!(stripe.footer_length));
    if let Some(number_of_rows) = stripe.number_of_rows {
        object.insert("number_of_rows".to_string(), json!(number_of_rows));
    }
    if !parse_details || *decompressed_budget == 0 {
        if parse_details && *decompressed_budget == 0 {
            object.insert("details_truncated".to_string(), Value::Bool(true));
        }
        if stripe.number_of_rows.unwrap_or(0) > 0 {
            decode_state.truncated = true;
        }
        return Ok(Value::Object(object));
    }
    let footer_raw = bytes
        .get(data_end..footer_end)
        .ok_or_else(|| format!("ORC: stripe {stripe_index} footer exceeds file"))?;
    let footer_limit = (*decompressed_budget).min(MAX_ORC_DECOMPRESSED_BYTES);
    let footer_bytes = match decompress_orc_with_limit(footer_raw, compression, footer_limit) {
        Ok(data) => data,
        Err(error) if error.contains("size limit") => {
            object.insert("details_truncated".to_string(), Value::Bool(true));
            if stripe.number_of_rows.unwrap_or(0) > 0 {
                decode_state.truncated = true;
            }
            return Ok(Value::Object(object));
        }
        Err(error) => {
            return Err(format!("ORC: stripe {stripe_index} footer: {error}"));
        }
    };
    *decompressed_budget = decompressed_budget.saturating_sub(footer_bytes.len());
    let OrcStripeFooterData {
        mut streams,
        encodings,
        writer_timezone,
    } = parse_orc_stripe_footer(&footer_bytes)
        .map_err(|error| format!("ORC: stripe {stripe_index} footer: {error}"))?;
    let mut index_cursor = stripe_start;
    let mut data_cursor = index_end;
    for stream in &mut streams {
        let length = usize::try_from(stream.length).map_err(|_| {
            format!("ORC: stripe {stripe_index} stream length exceeds address space")
        })?;
        if orc_is_index_stream(stream.kind_id) {
            stream.section = "index";
            stream.offset = index_cursor;
            index_cursor = index_cursor
                .checked_add(length)
                .ok_or_else(|| format!("ORC: stripe {stripe_index} index stream overflow"))?;
            if index_cursor > index_end {
                return Err(format!(
                    "ORC: stripe {stripe_index} index streams exceed index length"
                ));
            }
        } else {
            stream.section = "data";
            stream.offset = data_cursor;
            data_cursor = data_cursor
                .checked_add(length)
                .ok_or_else(|| format!("ORC: stripe {stripe_index} data stream overflow"))?;
            if data_cursor > data_end {
                return Err(format!(
                    "ORC: stripe {stripe_index} data streams exceed data length"
                ));
            }
        }
    }
    if index_cursor != index_end || data_cursor != data_end {
        return Err(format!(
            "ORC: stripe {stripe_index} stream sizes do not match index/data lengths"
        ));
    }
    let mut local_truncated = false;
    let streams_json: Vec<Value> = streams
        .iter()
        .map(|stream| {
            json!({
                "kind": orc_stream_kind_name(stream.kind_id),
                "kind_id": stream.kind_id,
                "column": stream.column,
                "length": stream.length,
                "offset": stream.offset,
                "section": stream.section,
            })
        })
        .collect();
    let encodings_json: Vec<Value> = encodings
        .iter()
        .map(|(kind_id, dictionary_size)| {
            let mut encoding = Map::new();
            encoding.insert(
                "kind".to_string(),
                Value::String(orc_encoding_kind_name(*kind_id)),
            );
            encoding.insert("kind_id".to_string(), json!(kind_id));
            if let Some(size) = dictionary_size {
                encoding.insert("dictionary_size".to_string(), json!(size));
            }
            Value::Object(encoding)
        })
        .collect();
    let mut footer = Map::new();
    footer.insert("streams".to_string(), Value::Array(streams_json));
    footer.insert("encodings".to_string(), Value::Array(encodings_json));
    if let Some(timezone) = writer_timezone {
        footer.insert("writer_timezone".to_string(), Value::String(timezone));
    }
    object.insert("footer".to_string(), Value::Object(footer));
    let mut row_indexes = Vec::new();
    for stream in &streams {
        if stream.kind_id != 6 {
            continue;
        }
        if *decompressed_budget == 0 {
            local_truncated = true;
            break;
        }
        let length = usize::try_from(stream.length)
            .map_err(|_| format!("ORC: stripe {stripe_index} row index overflow"))?;
        let end = stream
            .offset
            .checked_add(length)
            .ok_or_else(|| format!("ORC: stripe {stripe_index} row index overflow"))?;
        let raw = bytes
            .get(stream.offset..end)
            .ok_or_else(|| format!("ORC: stripe {stripe_index} row index exceeds file"))?;
        let stream_limit = (*decompressed_budget).min(MAX_ORC_DECOMPRESSED_BYTES);
        let index_bytes = match decompress_orc_with_limit(raw, compression, stream_limit) {
            Ok(data) => data,
            Err(error) if error.contains("size limit") => {
                local_truncated = true;
                break;
            }
            Err(error) => {
                return Err(format!(
                    "ORC: stripe {stripe_index} row index column {}: {error}",
                    stream.column
                ));
            }
        };
        *decompressed_budget = decompressed_budget.saturating_sub(index_bytes.len());
        let remaining_groups = MAX_ORC_TOTAL_ROW_INDEX_GROUPS.saturating_sub(*total_index_groups);
        if remaining_groups == 0 {
            local_truncated = true;
            break;
        }
        let max_groups = MAX_ORC_ROW_INDEX_GROUPS_PER_STREAM.min(remaining_groups);
        let (mut value, groups_truncated, groups) = parse_orc_row_index(&index_bytes, max_groups)
            .map_err(|error| {
            format!(
                "ORC: stripe {stripe_index} row index column {}: {error}",
                stream.column
            )
        })?;
        *total_index_groups = total_index_groups.saturating_add(groups);
        if groups_truncated {
            local_truncated = true;
        }
        if let Value::Object(index_object) = &mut value {
            index_object.insert("column".to_string(), json!(stream.column));
            index_object.insert(
                "column_path".to_string(),
                match usize::try_from(stream.column)
                    .ok()
                    .and_then(|column| column_paths.get(column).cloned().flatten())
                {
                    Some(path) => Value::String(path),
                    None => Value::Null,
                },
            );
        }
        row_indexes.push(value);
    }
    if !row_indexes.is_empty() {
        object.insert("row_index".to_string(), Value::Array(row_indexes));
    }
    if local_truncated {
        object.insert("details_truncated".to_string(), Value::Bool(true));
    }
    decode_orc_stripe_rows(
        bytes,
        stripe_index,
        stripe,
        &streams,
        &encodings,
        types,
        compression,
        decode_state,
    )?;
    Ok(Value::Object(object))
}

enum OrcDecodeError {
    Malformed(String),
    Truncated(String),
    Unsupported(String),
}

impl From<String> for OrcDecodeError {
    fn from(message: String) -> Self {
        Self::Malformed(message)
    }
}

struct OrcDecodeCursor {
    bytes: Vec<u8>,
    pos: usize,
}

impl OrcDecodeCursor {
    fn new(bytes: Vec<u8>) -> Self {
        Self { bytes, pos: 0 }
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        let byte = *self
            .bytes
            .get(self.pos)
            .ok_or_else(|| "truncated ORC data stream".to_string())?;
        self.pos = self
            .pos
            .checked_add(1)
            .ok_or_else(|| "ORC stream offset overflow".to_string())?;
        Ok(byte)
    }

    fn read_varint(&mut self) -> Result<u64, String> {
        let mut value = 0u64;
        for index in 0..10u32 {
            let byte = self.read_u8()?;
            if index == 9 {
                if byte & 0x80 != 0 {
                    return Err("varint too long".to_string());
                }
                if byte > 1 {
                    return Err("varint overflow".to_string());
                }
            }
            value |= u64::from(byte & 0x7f) << (index * 7);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("varint too long".to_string())
    }

    fn read_signed_varint(&mut self) -> Result<i64, String> {
        Ok(zigzag_decode(self.read_varint()?))
    }

    fn read_be_uint(&mut self, size: usize) -> Result<u64, String> {
        if size == 0 || size > 8 {
            return Err("invalid big-endian integer width".to_string());
        }
        let mut value = 0u64;
        for _ in 0..size {
            value = (value << 8) | u64::from(self.read_u8()?);
        }
        Ok(value)
    }
}

struct OrcByteRleReader {
    cursor: OrcDecodeCursor,
    repeat: bool,
    repeat_value: u8,
    literals: [u8; 128],
    literal_pos: usize,
    remaining: usize,
}

impl OrcByteRleReader {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            cursor: OrcDecodeCursor::new(bytes),
            repeat: false,
            repeat_value: 0,
            literals: [0; 128],
            literal_pos: 0,
            remaining: 0,
        }
    }

    fn refill(&mut self) -> Result<(), String> {
        let control = self.cursor.read_u8()?;
        if control < 0x80 {
            let count = usize::from(control) + 3;
            self.repeat_value = self.cursor.read_u8()?;
            self.repeat = true;
            self.remaining = count;
        } else {
            let count = 0x100usize - usize::from(control);
            for index in 0..count {
                let byte = self.cursor.read_u8()?;
                let slot = self
                    .literals
                    .get_mut(index)
                    .ok_or_else(|| "byte RLE literal count exceeds limit".to_string())?;
                *slot = byte;
            }
            self.repeat = false;
            self.literal_pos = 0;
            self.remaining = count;
        }
        Ok(())
    }

    fn next_byte(&mut self) -> Result<u8, String> {
        if self.remaining == 0 {
            self.refill()?;
        }
        self.remaining = self.remaining.saturating_sub(1);
        if self.repeat {
            Ok(self.repeat_value)
        } else {
            let value = *self
                .literals
                .get(self.literal_pos)
                .ok_or_else(|| "byte RLE literal index out of range".to_string())?;
            self.literal_pos = self
                .literal_pos
                .checked_add(1)
                .ok_or_else(|| "byte RLE literal index overflow".to_string())?;
            Ok(value)
        }
    }
}

struct OrcBitReader {
    bytes: OrcByteRleReader,
    current: u8,
    bit_index: u8,
}

impl OrcBitReader {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes: OrcByteRleReader::new(bytes),
            current: 0,
            bit_index: 8,
        }
    }

    fn next_bit(&mut self) -> Result<bool, String> {
        if self.bit_index >= 8 {
            self.current = self.bytes.next_byte()?;
            self.bit_index = 0;
        }
        let shift = 7u8.saturating_sub(self.bit_index);
        let bit = (self.current >> shift) & 1;
        self.bit_index = self.bit_index.saturating_add(1);
        Ok(bit != 0)
    }
}

struct OrcRleV1Reader {
    cursor: OrcDecodeCursor,
    signed: bool,
    literals: [i64; 128],
    literal_pos: usize,
    remaining: usize,
    repeat: bool,
    value: i64,
    delta: i64,
}

impl OrcRleV1Reader {
    fn new(bytes: Vec<u8>, signed: bool) -> Self {
        Self {
            cursor: OrcDecodeCursor::new(bytes),
            signed,
            literals: [0; 128],
            literal_pos: 0,
            remaining: 0,
            repeat: false,
            value: 0,
            delta: 0,
        }
    }

    fn refill(&mut self) -> Result<(), String> {
        let control = self.cursor.read_u8()?;
        if control < 0x80 {
            let count = usize::from(control) + 3;
            let delta_byte = self.cursor.read_u8()?;
            let delta = i64::from(delta_byte as i8);
            let raw = self.cursor.read_varint()?;
            let first = if self.signed {
                zigzag_decode(raw)
            } else {
                raw as i64
            };
            self.repeat = true;
            self.remaining = count;
            self.value = first;
            self.delta = delta;
        } else {
            let count = 0x100usize - usize::from(control);
            for index in 0..count {
                let raw = self.cursor.read_varint()?;
                let value = if self.signed {
                    zigzag_decode(raw)
                } else {
                    raw as i64
                };
                let slot = self
                    .literals
                    .get_mut(index)
                    .ok_or_else(|| "RLEv1 literal count exceeds limit".to_string())?;
                *slot = value;
            }
            self.repeat = false;
            self.literal_pos = 0;
            self.remaining = count;
        }
        Ok(())
    }

    fn next(&mut self) -> Result<i64, String> {
        if self.remaining == 0 {
            self.refill()?;
        }
        self.remaining = self.remaining.saturating_sub(1);
        if self.repeat {
            let value = self.value;
            self.value = self.value.wrapping_add(self.delta);
            Ok(value)
        } else {
            let value = *self
                .literals
                .get(self.literal_pos)
                .ok_or_else(|| "RLEv1 literal index out of range".to_string())?;
            self.literal_pos = self
                .literal_pos
                .checked_add(1)
                .ok_or_else(|| "RLEv1 literal index overflow".to_string())?;
            Ok(value)
        }
    }
}

fn orc_decode_rle_v2_bit_width(code: u32) -> usize {
    if code <= 23 {
        code as usize + 1
    } else {
        match code {
            24 => 26,
            25 => 28,
            26 => 30,
            27 => 32,
            28 => 40,
            29 => 48,
            30 => 56,
            _ => 64,
        }
    }
}

fn orc_closest_fixed_bits(bits: usize) -> usize {
    if bits == 0 {
        1
    } else if bits <= 24 {
        bits
    } else if bits <= 26 {
        26
    } else if bits <= 28 {
        28
    } else if bits <= 30 {
        30
    } else if bits <= 32 {
        32
    } else if bits <= 40 {
        40
    } else if bits <= 48 {
        48
    } else if bits <= 56 {
        56
    } else {
        64
    }
}

fn orc_load_patched_entry(
    patches: &[u64],
    patch_width: usize,
    patch_mask: u64,
    mut patch_index: usize,
    patch_list_length: usize,
) -> Result<(usize, usize, u64), String> {
    let mut gap_total = 0usize;
    loop {
        let entry = *patches
            .get(patch_index)
            .ok_or_else(|| "patched base patch list truncated".to_string())?;
        let gap = entry >> (patch_width as u32);
        let patch = entry & patch_mask;
        if gap == 255 && patch == 0 {
            gap_total = gap_total
                .checked_add(255)
                .ok_or_else(|| "patched base gap overflow".to_string())?;
            patch_index = patch_index
                .checked_add(1)
                .ok_or_else(|| "patched base patch index overflow".to_string())?;
            if patch_index >= patch_list_length {
                return Err("patched base gap exceeds patch list".to_string());
            }
        } else {
            let gap = usize::try_from(gap).map_err(|_| "patched base gap overflow".to_string())?;
            gap_total = gap_total
                .checked_add(gap)
                .ok_or_else(|| "patched base gap overflow".to_string())?;
            return Ok((patch_index, gap_total, patch));
        }
    }
}

fn orc_bit_mask(bits: usize) -> u64 {
    if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    }
}

fn read_orc_bitpacked_ints(
    cursor: &mut OrcDecodeCursor,
    count: usize,
    width: usize,
    output: &mut Vec<u64>,
) -> Result<(), String> {
    if width > 64 {
        return Err("RLEv2 bit width exceeds 64".to_string());
    }
    if width == 0 {
        for _ in 0..count {
            output.push(0);
        }
        return Ok(());
    }
    let mut current = 0u8;
    let mut bits_available = 0usize;
    for _ in 0..count {
        let mut value = 0u64;
        let mut bits_needed = width;
        while bits_needed > 0 {
            if bits_available == 0 {
                current = cursor.read_u8()?;
                bits_available = 8;
            }
            let take = bits_needed.min(bits_available);
            let shift = bits_available - take;
            let mask = if take >= 8 {
                0xffu8
            } else {
                ((1u16 << take) - 1) as u8
            };
            let chunk = (current >> (shift as u32)) & mask;
            value = (value << (take as u32)) | u64::from(chunk);
            bits_available -= take;
            bits_needed -= take;
        }
        output.push(value);
    }
    Ok(())
}

struct OrcRleV2Reader {
    cursor: OrcDecodeCursor,
    signed: bool,
    values: Vec<i64>,
    index: usize,
}

impl OrcRleV2Reader {
    fn new(bytes: Vec<u8>, signed: bool) -> Self {
        Self {
            cursor: OrcDecodeCursor::new(bytes),
            signed,
            values: Vec::with_capacity(512),
            index: 0,
        }
    }

    fn next(&mut self) -> Result<i64, String> {
        if self.index >= self.values.len() {
            self.values.clear();
            self.index = 0;
            self.refill()?;
        }
        let value = *self
            .values
            .get(self.index)
            .ok_or_else(|| "RLEv2 run produced no values".to_string())?;
        self.index = self.index.saturating_add(1);
        Ok(value)
    }

    fn refill(&mut self) -> Result<(), String> {
        let first = self.cursor.read_u8()?;
        let encoding = (first >> 6) & 0x03;
        match encoding {
            0 => {
                let width_bytes = usize::from((first >> 3) & 0x07) + 1;
                let count = usize::from(first & 0x07) + 3;
                let raw = self.cursor.read_be_uint(width_bytes)?;
                let value = if self.signed {
                    zigzag_decode(raw)
                } else {
                    raw as i64
                };
                for _ in 0..count {
                    self.values.push(value);
                }
            }
            1 => {
                let second = self.cursor.read_u8()?;
                let width_code = u32::from((first >> 1) & 0x1f);
                let width = orc_decode_rle_v2_bit_width(width_code);
                let count = ((usize::from(first & 0x01) << 8) | usize::from(second)) + 1;
                let mut raw_values = Vec::with_capacity(count);
                read_orc_bitpacked_ints(&mut self.cursor, count, width, &mut raw_values)?;
                for raw in raw_values {
                    let value = if self.signed {
                        zigzag_decode(raw)
                    } else {
                        raw as i64
                    };
                    self.values.push(value);
                }
            }
            2 => {
                self.refill_patched_base(first)?;
            }
            _ => {
                self.refill_delta(first)?;
            }
        }
        if self.values.is_empty() {
            return Err("RLEv2 run produced no values".to_string());
        }
        Ok(())
    }

    fn refill_patched_base(&mut self, first: u8) -> Result<(), String> {
        let second = self.cursor.read_u8()?;
        let width_code = u32::from((first >> 1) & 0x1f);
        let width = orc_decode_rle_v2_bit_width(width_code);
        let count = ((usize::from(first & 0x01) << 8) | usize::from(second)) + 1;
        let third = self.cursor.read_u8()?;
        let base_width = usize::from((third >> 5) & 0x07) + 1;
        let patch_width = orc_decode_rle_v2_bit_width(u32::from(third & 0x1f));
        let fourth = self.cursor.read_u8()?;
        let patch_gap_width = usize::from((fourth >> 5) & 0x07) + 1;
        let patch_list_length = usize::from(fourth & 0x1f);
        let base_raw = self.cursor.read_be_uint(base_width)?;
        let base_bits = base_width
            .checked_mul(8)
            .ok_or_else(|| "patched base width overflow".to_string())?;
        let sign_mask = 1u64
            .checked_shl(u32::try_from(base_bits.saturating_sub(1)).unwrap_or(63))
            .unwrap_or(0);
        let base = if base_bits > 0 && base_raw & sign_mask != 0 {
            let magnitude = base_raw & !sign_mask;
            -(magnitude as i64)
        } else {
            base_raw as i64
        };
        let mut unpacked = Vec::with_capacity(count);
        read_orc_bitpacked_ints(&mut self.cursor, count, width, &mut unpacked)?;
        let total_patch_bits = patch_width
            .checked_add(patch_gap_width)
            .ok_or_else(|| "patched base patch width overflow".to_string())?;
        if total_patch_bits > 64 {
            return Err("corrupt patched base patch width".to_string());
        }
        let patch_bit_size = orc_closest_fixed_bits(total_patch_bits);
        let mut patches = Vec::with_capacity(patch_list_length);
        read_orc_bitpacked_ints(
            &mut self.cursor,
            patch_list_length,
            patch_bit_size,
            &mut patches,
        )?;
        let patch_mask = orc_bit_mask(patch_width);
        let mut has_patch = patch_list_length > 0;
        let (mut patch_index, mut actual_gap, mut curr_patch) = if has_patch {
            orc_load_patched_entry(&patches, patch_width, patch_mask, 0, patch_list_length)?
        } else {
            (0usize, 0usize, 0u64)
        };
        for index in 0..count {
            let value = if has_patch && index == actual_gap {
                let shifted_patch = if width >= 64 {
                    if curr_patch != 0 {
                        return Err("patched base patch exceeds value width".to_string());
                    }
                    0
                } else {
                    curr_patch.wrapping_shl(width as u32)
                };
                let base_value = *unpacked
                    .get(index)
                    .ok_or_else(|| "patched base value missing".to_string())?;
                let patched_value = base_value | shifted_patch;
                patch_index = patch_index
                    .checked_add(1)
                    .ok_or_else(|| "patched base patch index overflow".to_string())?;
                if patch_index < patch_list_length {
                    let (next_index, gap, patch) = orc_load_patched_entry(
                        &patches,
                        patch_width,
                        patch_mask,
                        patch_index,
                        patch_list_length,
                    )?;
                    patch_index = next_index;
                    actual_gap = gap
                        .checked_add(index)
                        .ok_or_else(|| "patched base gap overflow".to_string())?;
                    curr_patch = patch;
                } else {
                    has_patch = false;
                }
                base.wrapping_add(patched_value as i64)
            } else {
                let base_value = *unpacked
                    .get(index)
                    .ok_or_else(|| "patched base value missing".to_string())?;
                base.wrapping_add(base_value as i64)
            };
            self.values.push(value);
        }
        Ok(())
    }

    fn refill_delta(&mut self, first: u8) -> Result<(), String> {
        let second = self.cursor.read_u8()?;
        let width_code = u32::from((first >> 1) & 0x1f);
        let width = if width_code == 0 {
            0
        } else {
            orc_decode_rle_v2_bit_width(width_code)
        };
        let extra_count = (usize::from(first & 0x01) << 8) | usize::from(second);
        let first_value = if self.signed {
            self.cursor.read_signed_varint()?
        } else {
            self.cursor.read_varint()? as i64
        };
        if width == 0 {
            let fixed_delta = self.cursor.read_signed_varint()?;
            self.values.push(first_value);
            let mut previous = first_value;
            for _ in 0..extra_count {
                let next = if fixed_delta == 0 {
                    first_value
                } else {
                    previous.wrapping_add(fixed_delta)
                };
                self.values.push(next);
                previous = next;
            }
        } else {
            let delta_base = self.cursor.read_signed_varint()?;
            self.values.push(first_value);
            let second_value = first_value.wrapping_add(delta_base);
            self.values.push(second_value);
            if extra_count > 1 {
                let remaining = extra_count - 1;
                let mut deltas = Vec::with_capacity(remaining);
                read_orc_bitpacked_ints(&mut self.cursor, remaining, width, &mut deltas)?;
                let mut previous = second_value;
                for delta in deltas {
                    let delta = delta as i64;
                    let next = if delta_base < 0 {
                        previous.wrapping_sub(delta)
                    } else {
                        previous.wrapping_add(delta)
                    };
                    self.values.push(next);
                    previous = next;
                }
            }
        }
        Ok(())
    }
}

enum OrcIntReader {
    V1(Box<OrcRleV1Reader>),
    V2(OrcRleV2Reader),
}

impl OrcIntReader {
    fn next(&mut self) -> Result<i64, String> {
        match self {
            Self::V1(reader) => reader.next(),
            Self::V2(reader) => reader.next(),
        }
    }
}

fn make_orc_int_reader(
    bytes: Vec<u8>,
    encoding_kind: u32,
    signed: bool,
) -> Result<OrcIntReader, String> {
    match encoding_kind {
        0 | 1 => Ok(OrcIntReader::V1(Box::new(OrcRleV1Reader::new(
            bytes, signed,
        )))),
        2 | 3 => Ok(OrcIntReader::V2(OrcRleV2Reader::new(bytes, signed))),
        other => Err(format!("unsupported ORC integer encoding {other}")),
    }
}

fn orc_parse_nanos(serialized: i64) -> Result<u32, String> {
    if serialized < 0 {
        return Err("negative timestamp nanos".to_string());
    }
    let zeros = (serialized & 7) as u32;
    let base = (serialized as u64) >> 3;
    let mut result = u32::try_from(base).map_err(|_| "timestamp nanos overflow".to_string())?;
    if zeros != 0 {
        let scale = match zeros {
            1 => 100u32,
            2 => 1_000,
            3 => 10_000,
            4 => 100_000,
            5 => 1_000_000,
            6 => 10_000_000,
            _ => 100_000_000,
        };
        result = result
            .checked_mul(scale)
            .ok_or_else(|| "timestamp nanos overflow".to_string())?;
    }
    if result > 999_999_999 {
        return Err("timestamp nanos out of range".to_string());
    }
    Ok(result)
}

fn decode_orc_decimal_value(
    cursor: &mut OrcDecodeCursor,
    scale: i64,
) -> Result<String, OrcDecodeError> {
    if scale < 0 {
        return Err(OrcDecodeError::Malformed(
            "negative decimal scale".to_string(),
        ));
    }
    let scale_usize = usize::try_from(scale)
        .map_err(|_| OrcDecodeError::Malformed("decimal scale overflow".to_string()))?;
    if scale_usize > MAX_ORC_DECIMAL_SCALE {
        return Err(OrcDecodeError::Truncated(
            "decimal scale exceeds decoded sample limit".to_string(),
        ));
    }
    let mut magnitude_le = Vec::new();
    let mut bit_offset = 0usize;
    for _ in 0..MAX_ORC_BIGINT_VARINT_BYTES {
        let byte = cursor.read_u8()?;
        let data = byte & 0x7f;
        for bit in 0..7u32 {
            if (data >> bit) & 1 != 0 {
                let target = bit_offset.saturating_add(bit as usize);
                let byte_index = target / 8;
                let bit_index = target % 8;
                if byte_index >= magnitude_le.len() {
                    magnitude_le.resize(byte_index.saturating_add(1), 0);
                }
                let slot = magnitude_le.get_mut(byte_index).ok_or_else(|| {
                    OrcDecodeError::Malformed("decimal bit index overflow".to_string())
                })?;
                *slot |= 1u8 << bit_index;
            }
        }
        bit_offset = bit_offset.saturating_add(7);
        if byte & 0x80 == 0 {
            let negative = magnitude_le
                .first()
                .map(|byte| byte & 1 != 0)
                .unwrap_or(false);
            if negative {
                let mut carry = 1u16;
                for byte in &mut magnitude_le {
                    let sum = u16::from(*byte) + carry;
                    *byte = sum as u8;
                    carry = sum >> 8;
                    if carry == 0 {
                        break;
                    }
                }
                if carry != 0 {
                    magnitude_le.push(carry as u8);
                }
            }
            let mut carry = 0u8;
            for byte in magnitude_le.iter_mut().rev() {
                let next_carry = *byte & 1;
                *byte = (*byte >> 1) | (carry << 7);
                carry = next_carry;
            }
            while magnitude_le.last() == Some(&0) {
                magnitude_le.pop();
            }
            let magnitude_be: Vec<u8> = magnitude_le.iter().rev().copied().collect();
            let twos_complement = if magnitude_be.is_empty() {
                vec![0u8]
            } else if negative {
                let mut bytes: Vec<u8> = magnitude_be.iter().map(|byte| !*byte).collect();
                let mut carry = 1u16;
                for byte in bytes.iter_mut().rev() {
                    let sum = u16::from(*byte) + carry;
                    *byte = sum as u8;
                    carry = sum >> 8;
                    if carry == 0 {
                        break;
                    }
                }
                if carry != 0 {
                    bytes.insert(0, carry as u8);
                }
                if bytes.first().is_none_or(|byte| byte & 0x80 == 0) {
                    bytes.insert(0, 0xff);
                }
                bytes
            } else {
                let mut bytes = magnitude_be;
                if bytes.first().is_some_and(|byte| byte & 0x80 != 0) {
                    bytes.insert(0, 0);
                }
                bytes
            };
            return Ok(decimal_bytes_to_string(&twos_complement, scale_usize));
        }
    }
    Err(OrcDecodeError::Truncated(
        "decimal value exceeds varint limit".to_string(),
    ))
}

enum OrcValueDecoder {
    Boolean(OrcBitReader),
    Byte(OrcByteRleReader),
    Integer(OrcIntReader),
    Float {
        data: Vec<u8>,
        pos: usize,
    },
    Double {
        data: Vec<u8>,
        pos: usize,
    },
    String {
        data: Vec<u8>,
        pos: usize,
        lengths: OrcIntReader,
        binary: bool,
        char_type: bool,
        max_length: Option<u64>,
    },
    Dictionary {
        data: Vec<u8>,
        offsets: Vec<usize>,
        indices: OrcIntReader,
        binary: bool,
        char_type: bool,
        max_length: Option<u64>,
    },
    Timestamp {
        seconds: OrcIntReader,
        nanos: OrcIntReader,
    },
    Date(OrcIntReader),
    Decimal {
        cursor: OrcDecodeCursor,
        scales: Option<OrcIntReader>,
        fallback_scale: i64,
    },
}

fn orc_read_fixed_slice<'a>(
    data: &'a [u8],
    pos: &mut usize,
    len: usize,
    label: &str,
) -> Result<&'a [u8], OrcDecodeError> {
    let end = pos
        .checked_add(len)
        .ok_or_else(|| OrcDecodeError::Malformed(format!("{label} offset overflow")))?;
    let slice = data
        .get(*pos..end)
        .ok_or_else(|| OrcDecodeError::Malformed(format!("truncated {label} stream")))?;
    *pos = end;
    Ok(slice)
}

fn orc_bytes_to_json(
    bytes: &[u8],
    binary: bool,
    char_type: bool,
    max_length: Option<u64>,
) -> Value {
    if binary {
        return json!({"$bytes": BASE64.encode(bytes)});
    }
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    if char_type {
        text = text.trim_end_matches(' ').to_string();
    }
    if let Some(maximum) = max_length
        .filter(|value| *value > 0)
        .and_then(|value| usize::try_from(value).ok())
        && text.chars().count() > maximum
    {
        text = text.chars().take(maximum).collect();
    }
    Value::String(text)
}

impl OrcValueDecoder {
    fn next_value(&mut self) -> Result<Value, OrcDecodeError> {
        match self {
            Self::Boolean(reader) => Ok(Value::Bool(reader.next_bit()?)),
            Self::Byte(reader) => Ok(json!(reader.next_byte()? as i8)),
            Self::Integer(reader) => Ok(json!(reader.next()?)),
            Self::Float { data, pos } => {
                let slice = orc_read_fixed_slice(data, pos, 4, "float")?;
                let raw: [u8; 4] = slice
                    .try_into()
                    .map_err(|_| OrcDecodeError::Malformed("truncated float value".to_string()))?;
                Ok(float_to_json(f64::from(f32::from_le_bytes(raw))))
            }
            Self::Double { data, pos } => {
                let slice = orc_read_fixed_slice(data, pos, 8, "double")?;
                let raw: [u8; 8] = slice
                    .try_into()
                    .map_err(|_| OrcDecodeError::Malformed("truncated double value".to_string()))?;
                Ok(float_to_json(f64::from_bits(u64::from_le_bytes(raw))))
            }
            Self::String {
                data,
                pos,
                lengths,
                binary,
                char_type,
                max_length,
            } => {
                let raw_length = lengths.next()?;
                if raw_length < 0 {
                    return Err(OrcDecodeError::Malformed(
                        "negative string/binary length".to_string(),
                    ));
                }
                let length = usize::try_from(raw_length)
                    .map_err(|_| OrcDecodeError::Malformed("string length overflow".to_string()))?;
                if length > MAX_ORC_SAMPLE_VALUE_BYTES {
                    return Err(OrcDecodeError::Truncated(format!(
                        "string/binary value length {length} exceeds sample cap"
                    )));
                }
                let slice = orc_read_fixed_slice(data, pos, length, "string/binary")?;
                Ok(orc_bytes_to_json(slice, *binary, *char_type, *max_length))
            }
            Self::Dictionary {
                data,
                offsets,
                indices,
                binary,
                char_type,
                max_length,
            } => {
                let raw_index = indices.next()?;
                if raw_index < 0 {
                    return Err(OrcDecodeError::Malformed(
                        "negative dictionary index".to_string(),
                    ));
                }
                let index = usize::try_from(raw_index).map_err(|_| {
                    OrcDecodeError::Malformed("dictionary index overflow".to_string())
                })?;
                let start = *offsets.get(index).ok_or_else(|| {
                    OrcDecodeError::Malformed(format!("dictionary index {index} out of range"))
                })?;
                let end = *offsets.get(index.saturating_add(1)).ok_or_else(|| {
                    OrcDecodeError::Malformed(format!("dictionary index {index} out of range"))
                })?;
                if end < start {
                    return Err(OrcDecodeError::Malformed(
                        "dictionary offset order is invalid".to_string(),
                    ));
                }
                let length = end - start;
                if length > MAX_ORC_SAMPLE_VALUE_BYTES {
                    return Err(OrcDecodeError::Truncated(format!(
                        "dictionary value length {length} exceeds sample cap"
                    )));
                }
                let slice = data.get(start..end).ok_or_else(|| {
                    OrcDecodeError::Malformed("dictionary data out of range".to_string())
                })?;
                Ok(orc_bytes_to_json(slice, *binary, *char_type, *max_length))
            }
            Self::Timestamp { seconds, nanos } => {
                let seconds_offset = seconds.next()?;
                let nanos_encoded = nanos.next()?;
                let nanos_value = orc_parse_nanos(nanos_encoded)?;
                let unix_seconds = seconds_offset
                    .checked_add(ORC_TIMESTAMP_BASE_SECONDS)
                    .ok_or_else(|| {
                        OrcDecodeError::Malformed("timestamp seconds overflow".to_string())
                    })?;
                let total_nanos = i128::from(unix_seconds)
                    .checked_mul(1_000_000_000)
                    .and_then(|value| value.checked_add(i128::from(nanos_value)))
                    .ok_or_else(|| {
                        OrcDecodeError::Malformed("timestamp nanos overflow".to_string())
                    })?;
                if let Ok(value) = i64::try_from(total_nanos) {
                    Ok(json!({"$timestamp_nanos": value}))
                } else {
                    Ok(json!({
                        "$timestamp_seconds": unix_seconds,
                        "nanos": nanos_value,
                    }))
                }
            }
            Self::Date(reader) => Ok(json!({"$date_days": reader.next()?})),
            Self::Decimal {
                cursor,
                scales,
                fallback_scale,
            } => {
                let scale = match scales.as_mut() {
                    Some(reader) => reader.next()?,
                    None => *fallback_scale,
                };
                Ok(Value::String(decode_orc_decimal_value(cursor, scale)?))
            }
        }
    }
}

struct OrcDecodedColumnSummary {
    id: usize,
    name: String,
    path: Option<String>,
    kind: String,
    status: &'static str,
    reason: Option<String>,
    values: u64,
}

struct OrcDecodeState {
    rows: Vec<Value>,
    columns: Vec<OrcDecodedColumnSummary>,
    row_budget: TabularRowBudget,
    max_rows: usize,
    truncated: bool,
    data_bytes_remaining: usize,
}

impl OrcDecodeState {
    fn new(
        types: &[OrcTypeInfo],
        column_paths: &[Option<String>],
        max_rows: usize,
        max_bytes: u64,
        budget: Option<Arc<ResourceBudget>>,
    ) -> Self {
        let mut columns = Vec::new();
        let mut truncated = false;
        if let Some(root) = types.first()
            && root.kind_id == 12
        {
            for (position, subtype) in root.subtypes.iter().enumerate() {
                if columns.len() >= MAX_ORC_DECODED_COLUMNS {
                    truncated = true;
                    break;
                }
                let Ok(id) = usize::try_from(*subtype) else {
                    continue;
                };
                let Some(ty) = types.get(id) else {
                    continue;
                };
                let name = root
                    .field_names
                    .get(position)
                    .cloned()
                    .unwrap_or_else(|| format!("field{}", position + 1));
                columns.push(OrcDecodedColumnSummary {
                    id,
                    name,
                    path: column_paths.get(id).cloned().flatten(),
                    kind: ty.kind.clone(),
                    status: "decoded",
                    reason: None,
                    values: 0,
                });
            }
        }
        Self {
            rows: Vec::new(),
            columns,
            row_budget: TabularRowBudget::new(budget, max_bytes),
            max_rows,
            truncated,
            data_bytes_remaining: MAX_ORC_TOTAL_DECODED_DATA_BYTES,
        }
    }

    fn mark_column(&mut self, summary_index: usize, status: &'static str, reason: String) {
        if let Some(column) = self.columns.get_mut(summary_index)
            && column.status == "decoded"
        {
            column.status = status;
            column.reason = Some(reason);
        }
    }

    fn columns_json(&self) -> Value {
        Value::Array(
            self.columns
                .iter()
                .map(|column| {
                    let mut object = Map::new();
                    object.insert("index".to_string(), json!(column.id));
                    object.insert("name".to_string(), Value::String(column.name.clone()));
                    object.insert(
                        "path".to_string(),
                        match &column.path {
                            Some(path) => Value::String(path.clone()),
                            None => Value::Null,
                        },
                    );
                    object.insert("kind".to_string(), Value::String(column.kind.clone()));
                    object.insert(
                        "status".to_string(),
                        Value::String(column.status.to_string()),
                    );
                    object.insert("values".to_string(), json!(column.values));
                    if let Some(reason) = &column.reason {
                        object.insert("reason".to_string(), Value::String(reason.clone()));
                    }
                    Value::Object(object)
                })
                .collect(),
        )
    }
}

fn orc_find_stream(streams: &[OrcStream], column: usize, kind_id: u32) -> Option<&OrcStream> {
    let column = u64::try_from(column).ok()?;
    streams.iter().find(|stream| {
        stream.column == column && stream.kind_id == kind_id && stream.section == "data"
    })
}

#[allow(clippy::too_many_arguments)]
fn orc_read_data_stream(
    bytes: &[u8],
    streams: &[OrcStream],
    column: usize,
    kind_id: u32,
    compression: u64,
    stripe_index: usize,
    state: &mut OrcDecodeState,
) -> Result<Option<Vec<u8>>, OrcDecodeError> {
    let Some(stream) = orc_find_stream(streams, column, kind_id) else {
        return Ok(None);
    };
    let length = usize::try_from(stream.length).map_err(|_| {
        OrcDecodeError::Malformed(format!(
            "stripe {stripe_index} column {column} stream length exceeds address space"
        ))
    })?;
    let end = stream.offset.checked_add(length).ok_or_else(|| {
        OrcDecodeError::Malformed(format!(
            "stripe {stripe_index} column {column} stream range overflow"
        ))
    })?;
    let raw = bytes.get(stream.offset..end).ok_or_else(|| {
        OrcDecodeError::Malformed(format!(
            "stripe {stripe_index} column {column} stream exceeds file"
        ))
    })?;
    if raw.is_empty() {
        return Ok(Some(Vec::new()));
    }
    if state.data_bytes_remaining == 0 {
        return Err(OrcDecodeError::Truncated(
            "ORC decoded stream byte budget exhausted".to_string(),
        ));
    }
    let limit = MAX_ORC_DECOMPRESSED_BYTES.min(state.data_bytes_remaining);
    match decompress_orc_with_limit(raw, compression, limit) {
        Ok(data) => {
            state.data_bytes_remaining = state.data_bytes_remaining.saturating_sub(data.len());
            Ok(Some(data))
        }
        Err(error) if error.contains("size limit") => Err(OrcDecodeError::Truncated(format!(
            "stripe {stripe_index} column {column} decoded stream exceeds size limit: {error}"
        ))),
        Err(error) if error.contains("unsupported compression") => Err(
            OrcDecodeError::Unsupported(format!("stripe {stripe_index} column {column}: {error}")),
        ),
        Err(error) => Err(OrcDecodeError::Malformed(format!(
            "stripe {stripe_index} column {column}: {error}"
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
fn orc_read_data_stream_or_empty(
    bytes: &[u8],
    streams: &[OrcStream],
    column: usize,
    kind_id: u32,
    compression: u64,
    stripe_index: usize,
    state: &mut OrcDecodeState,
) -> Result<Vec<u8>, OrcDecodeError> {
    Ok(orc_read_data_stream(
        bytes,
        streams,
        column,
        kind_id,
        compression,
        stripe_index,
        state,
    )?
    .unwrap_or_default())
}

#[allow(clippy::too_many_arguments)]
fn orc_build_dictionary_decoder(
    bytes: &[u8],
    streams: &[OrcStream],
    column: usize,
    encoding_kind: u32,
    dictionary_size: Option<u64>,
    binary: bool,
    char_type: bool,
    max_length: Option<u64>,
    compression: u64,
    stripe_index: usize,
    state: &mut OrcDecodeState,
) -> Result<OrcValueDecoder, OrcDecodeError> {
    let dictionary_data =
        orc_read_data_stream_or_empty(bytes, streams, column, 3, compression, stripe_index, state)?;
    let length_data =
        orc_read_data_stream(bytes, streams, column, 2, compression, stripe_index, state)?;
    let index_data =
        orc_read_data_stream_or_empty(bytes, streams, column, 1, compression, stripe_index, state)?;
    let dictionary_size = dictionary_size.unwrap_or(0);
    let dictionary_size = usize::try_from(dictionary_size).map_err(|_| {
        OrcDecodeError::Truncated("dictionary size exceeds decoded sample limit".to_string())
    })?;
    if dictionary_size > MAX_ORC_DICTIONARY_ENTRIES {
        return Err(OrcDecodeError::Truncated(
            "dictionary size exceeds decoded sample limit".to_string(),
        ));
    }
    let mut offsets = Vec::with_capacity(dictionary_size.saturating_add(1));
    if dictionary_size > 0 {
        let length_bytes = length_data.ok_or_else(|| {
            OrcDecodeError::Malformed("missing dictionary LENGTH stream".to_string())
        })?;
        let mut length_reader = make_orc_int_reader(length_bytes, encoding_kind, false)?;
        let mut offset = 0usize;
        for _ in 0..dictionary_size {
            let length = length_reader.next()?;
            if length < 0 {
                return Err(OrcDecodeError::Malformed(
                    "negative dictionary entry length".to_string(),
                ));
            }
            let length = usize::try_from(length)
                .map_err(|_| OrcDecodeError::Malformed("dictionary length overflow".to_string()))?;
            offsets.push(offset);
            offset = offset.checked_add(length).ok_or_else(|| {
                OrcDecodeError::Malformed("dictionary length overflow".to_string())
            })?;
            if offset > dictionary_data.len() {
                return Err(OrcDecodeError::Malformed(
                    "dictionary lengths exceed DICTIONARY_DATA stream".to_string(),
                ));
            }
        }
        offsets.push(offset);
    } else {
        offsets.push(0);
    }
    let indices = make_orc_int_reader(index_data, encoding_kind, false)?;
    Ok(OrcValueDecoder::Dictionary {
        data: dictionary_data,
        offsets,
        indices,
        binary,
        char_type,
        max_length,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_orc_value_decoder(
    bytes: &[u8],
    streams: &[OrcStream],
    column: usize,
    type_info: &OrcTypeInfo,
    encoding_kind: u32,
    dictionary_size: Option<u64>,
    compression: u64,
    stripe_index: usize,
    state: &mut OrcDecodeState,
) -> Result<OrcValueDecoder, OrcDecodeError> {
    let reject_encoding = |allowed: &str| {
        OrcDecodeError::Unsupported(format!(
            "unsupported encoding {} for {} (expected {allowed})",
            orc_encoding_kind_name(encoding_kind),
            type_info.kind
        ))
    };
    match type_info.kind_id {
        0 => {
            if encoding_kind != 0 {
                return Err(reject_encoding("DIRECT"));
            }
            let data = orc_read_data_stream_or_empty(
                bytes,
                streams,
                column,
                1,
                compression,
                stripe_index,
                state,
            )?;
            Ok(OrcValueDecoder::Boolean(OrcBitReader::new(data)))
        }
        1 => {
            if encoding_kind != 0 {
                return Err(reject_encoding("DIRECT"));
            }
            let data = orc_read_data_stream_or_empty(
                bytes,
                streams,
                column,
                1,
                compression,
                stripe_index,
                state,
            )?;
            Ok(OrcValueDecoder::Byte(OrcByteRleReader::new(data)))
        }
        2..=4 => {
            if encoding_kind != 0 && encoding_kind != 2 {
                return Err(reject_encoding("DIRECT or DIRECT_V2"));
            }
            let data = orc_read_data_stream_or_empty(
                bytes,
                streams,
                column,
                1,
                compression,
                stripe_index,
                state,
            )?;
            let reader = make_orc_int_reader(data, encoding_kind, true)?;
            Ok(OrcValueDecoder::Integer(reader))
        }
        5 => {
            if encoding_kind != 0 {
                return Err(reject_encoding("DIRECT"));
            }
            let data = orc_read_data_stream_or_empty(
                bytes,
                streams,
                column,
                1,
                compression,
                stripe_index,
                state,
            )?;
            Ok(OrcValueDecoder::Float { data, pos: 0 })
        }
        6 => {
            if encoding_kind != 0 {
                return Err(reject_encoding("DIRECT"));
            }
            let data = orc_read_data_stream_or_empty(
                bytes,
                streams,
                column,
                1,
                compression,
                stripe_index,
                state,
            )?;
            Ok(OrcValueDecoder::Double { data, pos: 0 })
        }
        7 | 16 | 17 | 8 => {
            let binary = type_info.kind_id == 8;
            let char_type = type_info.kind_id == 17;
            let max_length = if type_info.kind_id == 16 || type_info.kind_id == 17 {
                type_info.maximum_length
            } else {
                None
            };
            match encoding_kind {
                0 | 2 => {
                    let data = orc_read_data_stream_or_empty(
                        bytes,
                        streams,
                        column,
                        1,
                        compression,
                        stripe_index,
                        state,
                    )?;
                    let length_data = orc_read_data_stream_or_empty(
                        bytes,
                        streams,
                        column,
                        2,
                        compression,
                        stripe_index,
                        state,
                    )?;
                    let lengths = make_orc_int_reader(length_data, encoding_kind, false)?;
                    Ok(OrcValueDecoder::String {
                        data,
                        pos: 0,
                        lengths,
                        binary,
                        char_type,
                        max_length,
                    })
                }
                1 | 3 => orc_build_dictionary_decoder(
                    bytes,
                    streams,
                    column,
                    encoding_kind,
                    dictionary_size,
                    binary,
                    char_type,
                    max_length,
                    compression,
                    stripe_index,
                    state,
                ),
                _ => Err(reject_encoding(
                    "DIRECT, DIRECT_V2, DICTIONARY or DICTIONARY_V2",
                )),
            }
        }
        9 | 18 => {
            if encoding_kind != 0 && encoding_kind != 2 {
                return Err(reject_encoding("DIRECT or DIRECT_V2"));
            }
            let seconds_data = orc_read_data_stream_or_empty(
                bytes,
                streams,
                column,
                1,
                compression,
                stripe_index,
                state,
            )?;
            let nanos_data = orc_read_data_stream_or_empty(
                bytes,
                streams,
                column,
                5,
                compression,
                stripe_index,
                state,
            )?;
            let seconds = make_orc_int_reader(seconds_data, encoding_kind, true)?;
            let nanos = make_orc_int_reader(nanos_data, encoding_kind, false)?;
            Ok(OrcValueDecoder::Timestamp { seconds, nanos })
        }
        14 => {
            if encoding_kind != 0 && encoding_kind != 2 {
                return Err(reject_encoding("DIRECT or DIRECT_V2"));
            }
            let data = orc_read_data_stream_or_empty(
                bytes,
                streams,
                column,
                1,
                compression,
                stripe_index,
                state,
            )?;
            let scale_data =
                orc_read_data_stream(bytes, streams, column, 5, compression, stripe_index, state)?;
            let scales = match scale_data {
                Some(bytes) => Some(make_orc_int_reader(bytes, encoding_kind, true)?),
                None => None,
            };
            let fallback_scale = match type_info.scale {
                Some(scale) => i64::try_from(scale)
                    .map_err(|_| OrcDecodeError::Malformed("decimal scale overflow".to_string()))?,
                None => 0,
            };
            Ok(OrcValueDecoder::Decimal {
                cursor: OrcDecodeCursor::new(data),
                scales,
                fallback_scale,
            })
        }
        15 => {
            if encoding_kind != 0 && encoding_kind != 2 {
                return Err(reject_encoding("DIRECT or DIRECT_V2"));
            }
            let data = orc_read_data_stream_or_empty(
                bytes,
                streams,
                column,
                1,
                compression,
                stripe_index,
                state,
            )?;
            let reader = make_orc_int_reader(data, encoding_kind, true)?;
            Ok(OrcValueDecoder::Date(reader))
        }
        _ => Err(OrcDecodeError::Unsupported(format!(
            "nested or unsupported ORC type {}",
            type_info.kind
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
fn orc_build_column_decoder(
    bytes: &[u8],
    streams: &[OrcStream],
    column: usize,
    type_info: &OrcTypeInfo,
    encoding: OrcEncodingInfo,
    compression: u64,
    stripe_index: usize,
    state: &mut OrcDecodeState,
) -> Result<(Option<OrcBitReader>, OrcValueDecoder), OrcDecodeError> {
    let present_data =
        orc_read_data_stream(bytes, streams, column, 0, compression, stripe_index, state)?;
    let present = present_data.map(OrcBitReader::new);
    let (encoding_kind, dictionary_size) = encoding;
    let value = build_orc_value_decoder(
        bytes,
        streams,
        column,
        type_info,
        encoding_kind,
        dictionary_size,
        compression,
        stripe_index,
        state,
    )?;
    Ok((present, value))
}

struct OrcActiveColumn {
    summary_index: usize,
    column_id: usize,
    name: String,
    present: Option<OrcBitReader>,
    value: OrcValueDecoder,
}

#[allow(clippy::too_many_arguments)]
fn decode_orc_stripe_rows(
    bytes: &[u8],
    stripe_index: usize,
    stripe: &OrcStripeInfo,
    streams: &[OrcStream],
    encodings: &[OrcEncodingInfo],
    types: &[OrcTypeInfo],
    compression: u64,
    state: &mut OrcDecodeState,
) -> Result<(), String> {
    let stripe_rows = stripe.number_of_rows.unwrap_or(0);
    if stripe_rows == 0 {
        return Ok(());
    }
    let remaining_cap = state.max_rows.saturating_sub(state.rows.len());
    let cap_u64 = u64::try_from(remaining_cap).unwrap_or(u64::MAX);
    let rows_to_decode_u64 = stripe_rows.min(cap_u64);
    let rows_to_decode = usize::try_from(rows_to_decode_u64).map_err(|_| {
        format!("ORC: stripe {stripe_index} decoded row count exceeds address space")
    })?;
    if rows_to_decode == 0 {
        state.truncated = true;
        return Ok(());
    }
    if rows_to_decode_u64 < stripe_rows {
        state.truncated = true;
    }
    let mut root_present =
        match orc_read_data_stream(bytes, streams, 0, 0, compression, stripe_index, state) {
            Ok(Some(data)) => Some(OrcBitReader::new(data)),
            Ok(None) => None,
            Err(OrcDecodeError::Malformed(message)) => {
                return Err(format!(
                    "ORC: stripe {stripe_index} root present: {message}"
                ));
            }
            Err(OrcDecodeError::Truncated(message)) => {
                for index in 0..state.columns.len() {
                    state.mark_column(index, "truncated", message.clone());
                }
                state.truncated = true;
                return Ok(());
            }
            Err(OrcDecodeError::Unsupported(message)) => {
                for index in 0..state.columns.len() {
                    state.mark_column(index, "unsupported", message.clone());
                }
                state.truncated = true;
                return Ok(());
            }
        };
    let root_columns: Vec<(usize, usize, String)> = state
        .columns
        .iter()
        .enumerate()
        .map(|(summary_index, column)| (summary_index, column.id, column.name.clone()))
        .collect();
    let mut active_columns = Vec::new();
    for (summary_index, column_id, name) in root_columns {
        let Some(encoding) = encodings.get(column_id).copied() else {
            state.mark_column(
                summary_index,
                "unsupported",
                format!("missing encoding for column {column_id}"),
            );
            state.truncated = true;
            continue;
        };
        let Some(type_info) = types.get(column_id) else {
            state.mark_column(
                summary_index,
                "unsupported",
                format!("missing type for column {column_id}"),
            );
            state.truncated = true;
            continue;
        };
        match orc_build_column_decoder(
            bytes,
            streams,
            column_id,
            type_info,
            encoding,
            compression,
            stripe_index,
            state,
        ) {
            Ok((present, value)) => active_columns.push(OrcActiveColumn {
                summary_index,
                column_id,
                name,
                present,
                value,
            }),
            Err(OrcDecodeError::Malformed(message)) => {
                return Err(format!(
                    "ORC: stripe {stripe_index} column {column_id}: {message}"
                ));
            }
            Err(OrcDecodeError::Truncated(message)) => {
                state.mark_column(summary_index, "truncated", message);
                state.truncated = true;
            }
            Err(OrcDecodeError::Unsupported(message)) => {
                state.mark_column(summary_index, "unsupported", message);
                state.truncated = true;
            }
        }
    }
    if active_columns.is_empty() {
        state.truncated = true;
        return Ok(());
    }
    let mut processed = 0usize;
    let mut aborted = false;
    for _ in 0..rows_to_decode {
        let root_is_present = match root_present.as_mut() {
            Some(reader) => match reader.next_bit() {
                Ok(value) => value,
                Err(error) => {
                    return Err(format!("ORC: stripe {stripe_index} root present: {error}"));
                }
            },
            None => true,
        };
        let mut row = Map::new();
        for column in &mut active_columns {
            if !root_is_present {
                row.insert(column.name.clone(), Value::Null);
                continue;
            }
            let is_present = match column.present.as_mut() {
                Some(reader) => match reader.next_bit() {
                    Ok(value) => value,
                    Err(error) => {
                        return Err(format!(
                            "ORC: stripe {stripe_index} column {} present: {error}",
                            column.column_id
                        ));
                    }
                },
                None => true,
            };
            if !is_present {
                row.insert(column.name.clone(), Value::Null);
                continue;
            }
            match column.value.next_value() {
                Ok(value) => {
                    row.insert(column.name.clone(), value);
                    if let Some(summary) = state.columns.get_mut(column.summary_index) {
                        summary.values = summary.values.saturating_add(1);
                    }
                }
                Err(OrcDecodeError::Malformed(message)) => {
                    return Err(format!(
                        "ORC: stripe {stripe_index} column {}: {message}",
                        column.column_id
                    ));
                }
                Err(OrcDecodeError::Truncated(message)) => {
                    state.mark_column(column.summary_index, "truncated", message);
                    state.truncated = true;
                    aborted = true;
                    break;
                }
                Err(OrcDecodeError::Unsupported(message)) => {
                    state.mark_column(column.summary_index, "unsupported", message);
                    state.truncated = true;
                    aborted = true;
                    break;
                }
            }
        }
        if aborted {
            break;
        }
        let row_value = Value::Object(row);
        if !state.row_budget.charge(json_cost(&row_value)) {
            state.truncated = true;
            break;
        }
        state.rows.push(row_value);
        processed = processed.saturating_add(1);
    }
    if aborted || u64::try_from(processed).unwrap_or(u64::MAX) < rows_to_decode_u64 {
        state.truncated = true;
    }
    Ok(())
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

fn extend_orc_output(output: &mut Vec<u8>, data: &[u8], limit: usize) -> Result<(), String> {
    let total = output
        .len()
        .checked_add(data.len())
        .ok_or_else(|| "ORC: decompressed metadata exceeds size limit".to_string())?;
    if total > limit {
        return Err("ORC: decompressed metadata exceeds size limit".to_string());
    }
    output.extend_from_slice(data);
    Ok(())
}

fn decompress_orc(data: &[u8], compression: u64) -> Result<Vec<u8>, String> {
    decompress_orc_with_limit(data, compression, MAX_ORC_DECOMPRESSED_BYTES)
}

fn decompress_orc_with_limit(
    data: &[u8],
    compression: u64,
    limit: usize,
) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    if compression == 0 {
        if data.len() > limit {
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
            extend_orc_output(&mut output, block, limit)?;
            continue;
        }
        match compression {
            1 => {
                let remaining = limit.saturating_sub(output.len());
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
                extend_orc_output(&mut output, &decoded, limit)?;
            }
            2 => {
                let expected = snap::raw::decompress_len(block)
                    .map_err(|error| format!("ORC snappy: {error}"))?;
                let remaining = limit.saturating_sub(output.len());
                if expected > remaining {
                    return Err("ORC: decompressed metadata exceeds size limit".to_string());
                }
                let decoded = snap::raw::Decoder::new()
                    .decompress_vec(block)
                    .map_err(|error| format!("ORC snappy: {error}"))?;
                extend_orc_output(&mut output, &decoded, limit)?;
            }
            3 => return Err("ORC: unsupported compression kind 3 (LZO)".to_string()),
            4 => {
                let remaining = limit.saturating_sub(output.len());
                let decoded = decompress_orc_lz4_block(block, remaining)?;
                extend_orc_output(&mut output, &decoded, limit)?;
            }
            5 => {
                let remaining = limit.saturating_sub(output.len());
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
                extend_orc_output(&mut output, &decoded, limit)?;
            }
            other => return Err(format!("ORC: unsupported compression kind {other}")),
        }
    }
    Ok(output)
}

fn decompress_orc_lz4_block(block: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    if limit == 0 {
        if block.is_empty() {
            return Ok(Vec::new());
        }
        return Err("ORC: decompressed metadata exceeds size limit".to_string());
    }
    let mut capacity = limit.clamp(1, 256 * 1024);
    loop {
        let mut decoded = vec![0u8; capacity];
        match lz4_flex::block::decompress_into(block, &mut decoded) {
            Ok(written) => {
                decoded.truncate(written);
                return Ok(decoded);
            }
            Err(lz4_flex::block::DecompressError::OutputTooSmall { expected, .. }) => {
                if expected > limit {
                    return Err("ORC: decompressed metadata exceeds size limit".to_string());
                }
                let next = expected.max(capacity.saturating_mul(2)).min(limit);
                if next <= capacity {
                    return Err("ORC: decompressed metadata exceeds size limit".to_string());
                }
                capacity = next;
            }
            Err(error) => return Err(format!("ORC lz4: {error}")),
        }
    }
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
