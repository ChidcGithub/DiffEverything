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

/// Parse ORC metadata, column schemas, column/stripe statistics and stripe
/// indexes without decoding encoded column data streams.
///
/// ORC's footer, metadata and stripe footers are protobuf messages. This
/// parser decodes their schema, statistics, streams/encodings and row-index
/// summaries with checked bounds. The stripe payload region is also hashed so
/// row-data changes remain visible. Full ORC row decoding (RLEv1/RLEv2,
/// dictionaries, bit-packing, etc.) is intentionally not implemented, and
/// LZO/LZ4 metadata compression remains unsupported; both are documented
/// limitations.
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
            &mut detail_budget,
            &mut total_index_groups,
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
    decompressed_budget: &mut usize,
    total_index_groups: &mut usize,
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
    Ok(Value::Object(object))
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
