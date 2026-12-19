//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use serde_json::json;

#[test]
fn rejects_invalid_parquet_avro_and_orc() {
    assert!(parse_parquet(b"not parquet").is_err());
    assert!(parse_avro(b"not avro").is_err());
    assert!(parse_orc(b"not orc").is_err());
}

#[derive(Clone, Copy)]
enum ParquetColumn<'a> {
    Int32(&'a [i32], Option<&'a [i16]>),
    Int64(&'a [i64], Option<&'a [i16]>),
    Double(&'a [f64], Option<&'a [i16]>),
    ByteArray(&'a [&'a [u8]], Option<&'a [i16]>),
}

fn write_parquet(schema_text: &str, columns: &[ParquetColumn<'_>]) -> Vec<u8> {
    use parquet::data_type::{ByteArray, ByteArrayType, DoubleType, Int32Type, Int64Type};
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;
    use std::sync::Arc;

    let schema = Arc::new(parse_message_type(schema_text).unwrap());
    let mut buffer = Vec::new();
    let mut writer = SerializedFileWriter::new(&mut buffer, schema, Arc::default()).unwrap();
    {
        let mut row_group = writer.next_row_group().unwrap();
        for column in columns {
            let mut column_writer = row_group.next_column().unwrap().unwrap();
            match *column {
                ParquetColumn::Int32(values, def_levels) => {
                    column_writer
                        .typed::<Int32Type>()
                        .write_batch(values, def_levels, None)
                        .unwrap();
                }
                ParquetColumn::Int64(values, def_levels) => {
                    column_writer
                        .typed::<Int64Type>()
                        .write_batch(values, def_levels, None)
                        .unwrap();
                }
                ParquetColumn::Double(values, def_levels) => {
                    column_writer
                        .typed::<DoubleType>()
                        .write_batch(values, def_levels, None)
                        .unwrap();
                }
                ParquetColumn::ByteArray(values, def_levels) => {
                    let values = values
                        .iter()
                        .map(|value| ByteArray::from(*value))
                        .collect::<Vec<_>>();
                    column_writer
                        .typed::<ByteArrayType>()
                        .write_batch(&values, def_levels, None)
                        .unwrap();
                }
            }
            column_writer.close().unwrap();
        }
        row_group.close().unwrap();
    }
    writer.close().unwrap();
    buffer
}

#[test]
fn parses_parquet_schema_and_values_semantically() {
    let schema = r#"
        message schema {
            required INT32 id;
            optional BYTE_ARRAY name (UTF8);
            required INT64 amount (DECIMAL(8,2));
            optional group meta {
                required INT32 count;
            }
            required DOUBLE score;
        }
    "#;
    let present = [1i16];
    let file = write_parquet(
        schema,
        &[
            ParquetColumn::Int32(&[1], None),
            ParquetColumn::ByteArray(&[b"alpha".as_slice()], Some(&present)),
            ParquetColumn::Int64(&[1234], None),
            ParquetColumn::Int32(&[7], Some(&present)),
            ParquetColumn::Double(&[1.5], None),
        ],
    );
    let parsed = parse_parquet(&file).unwrap();
    assert_eq!(parsed["num_rows"], 1);
    assert_eq!(parsed["row_group_count"], 1);
    assert_eq!(parsed["rows_truncated"], false);
    assert_eq!(parsed["schema"]["kind"], "group");
    assert_eq!(parsed["schema"]["name"], "schema");

    let fields = parsed["schema"]["fields"].as_array().unwrap();
    let field = |name: &str| {
        fields
            .iter()
            .find(|field| field["name"] == name)
            .unwrap_or_else(|| panic!("missing field {name}"))
    };

    let id = field("id");
    assert_eq!(id["kind"], "primitive");
    assert_eq!(id["physical_type"], "INT32");
    assert_eq!(id["repetition"], "REQUIRED");
    assert_eq!(id["nullable"], false);

    let name = field("name");
    assert_eq!(name["physical_type"], "BYTE_ARRAY");
    assert_eq!(name["repetition"], "OPTIONAL");
    assert_eq!(name["nullable"], true);
    assert_eq!(name["converted_type"], "UTF8");

    let amount = field("amount");
    assert_eq!(amount["physical_type"], "INT64");
    assert_eq!(amount["converted_type"], "DECIMAL");
    assert_eq!(amount["precision"], 8);
    assert_eq!(amount["scale"], 2);

    let meta = field("meta");
    assert_eq!(meta["kind"], "group");
    assert_eq!(meta["repetition"], "OPTIONAL");
    assert_eq!(meta["nullable"], true);
    assert_eq!(meta["fields"][0]["name"], "count");
    assert_eq!(meta["fields"][0]["physical_type"], "INT32");

    let row = &parsed["rows"][0];
    assert_eq!(row["id"], 1);
    assert_eq!(row["name"], "alpha");
    assert_eq!(row["amount"], "12.34");
    assert_eq!(row["meta"]["count"], 7);
    assert_eq!(row["score"], 1.5);
}

fn write_parquet_map(entries: &[(&str, i32)]) -> Vec<u8> {
    use parquet::data_type::{ByteArray, ByteArrayType, Int32Type};
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;
    use std::sync::Arc;

    let schema = Arc::new(
        parse_message_type(
            r#"
            message schema {
                required group labels (MAP) {
                    repeated group key_value {
                        required BYTE_ARRAY key (UTF8);
                        required INT32 value;
                    }
                }
            }
            "#,
        )
        .unwrap(),
    );
    let keys = entries
        .iter()
        .map(|(key, _)| ByteArray::from(key.as_bytes()))
        .collect::<Vec<_>>();
    let values = entries.iter().map(|(_, value)| *value).collect::<Vec<_>>();
    let def_levels = vec![1i16; entries.len()];
    let mut rep_levels = vec![1i16; entries.len()];
    if let Some(first) = rep_levels.first_mut() {
        *first = 0;
    }

    let mut buffer = Vec::new();
    let mut writer = SerializedFileWriter::new(&mut buffer, schema, Arc::default()).unwrap();
    {
        let mut row_group = writer.next_row_group().unwrap();
        let mut column_writer = row_group.next_column().unwrap().unwrap();
        column_writer
            .typed::<ByteArrayType>()
            .write_batch(&keys, Some(&def_levels), Some(&rep_levels))
            .unwrap();
        column_writer.close().unwrap();
        let mut column_writer = row_group.next_column().unwrap().unwrap();
        column_writer
            .typed::<Int32Type>()
            .write_batch(&values, Some(&def_levels), Some(&rep_levels))
            .unwrap();
        column_writer.close().unwrap();
        row_group.close().unwrap();
    }
    writer.close().unwrap();
    buffer
}

#[test]
fn parquet_normalizes_non_finite_floats_and_map_order() {
    let ratios = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1.5];
    let file = write_parquet(
        "message schema { required DOUBLE ratio; }",
        &[ParquetColumn::Double(&ratios, None)],
    );
    let parsed = parse_parquet(&file).unwrap();
    assert_eq!(parsed["rows"][0]["ratio"], json!({"$float": "nan"}));
    assert_eq!(parsed["rows"][1]["ratio"], json!({"$float": "inf"}));
    assert_eq!(parsed["rows"][2]["ratio"], json!({"$float": "-inf"}));
    assert_eq!(parsed["rows"][3]["ratio"], 1.5);

    let left = parse_parquet(&write_parquet_map(&[("b", 2), ("a", 1)])).unwrap();
    let right = parse_parquet(&write_parquet_map(&[("a", 1), ("b", 2)])).unwrap();
    assert_eq!(left["rows"], right["rows"]);
    assert_eq!(
        left["rows"][0]["labels"],
        json!([
            {"key": "a", "value": 1},
            {"key": "b", "value": 2},
        ])
    );
}

#[test]
fn parses_avro_binary_and_logical_values() {
    use apache_avro::types::{Record, Value as AvroValue};
    use apache_avro::{Decimal as AvroDecimal, Schema, Writer};
    use std::collections::HashMap;

    let schema = Schema::parse_str(
        r#"
        {
            "type": "record",
            "name": "Row",
            "fields": [
                {"name": "blob", "type": "bytes"},
                {"name": "fixed", "type": {"type": "fixed", "name": "Pair", "size": 2}},
                {
                    "name": "amount",
                    "type": {"type": "bytes", "logicalType": "decimal", "precision": 8, "scale": 2}
                },
                {"name": "ratio", "type": "double"},
                {"name": "labels", "type": {"type": "map", "values": "long"}}
            ]
        }
        "#,
    )
    .unwrap();
    let mut labels = HashMap::new();
    labels.insert("b".to_string(), AvroValue::Long(2));
    labels.insert("a".to_string(), AvroValue::Long(1));
    let mut record = Record::new(&schema).unwrap();
    record.put("blob", AvroValue::Bytes(vec![0, 1, 2]));
    record.put("fixed", AvroValue::Fixed(2, vec![0xde, 0xad]));
    record.put(
        "amount",
        AvroValue::Decimal(AvroDecimal::from(vec![0x04, 0xd2])),
    );
    record.put("ratio", AvroValue::Double(f64::NAN));
    record.put("labels", AvroValue::Map(labels));

    let mut writer = Writer::new(&schema, Vec::new()).unwrap();
    writer.append_value(record).unwrap();
    writer.flush().unwrap();
    let file = writer.into_inner().unwrap();

    let parsed = parse_avro(&file).unwrap();
    assert_eq!(parsed["schema"]["type"], "record");
    let row = &parsed["rows"][0];
    assert_eq!(row["blob"], json!({"$bytes": "AAEC"}));
    assert_eq!(row["fixed"], json!({"$bytes": "3q0="}));
    assert_eq!(row["amount"], "12.34");
    assert_eq!(row["ratio"], json!({"$float": "nan"}));
    assert_eq!(row["labels"], json!({"a": 1, "b": 2}));
}

#[test]
fn formats_avro_decimal_bytes_canonically() {
    assert_eq!(decimal_bytes_to_string(&[0x04, 0xd2], 2), "12.34");
    assert_eq!(decimal_bytes_to_string(&[0xff], 2), "-0.01");
    assert_eq!(decimal_bytes_to_string(&[0x80], 2), "-1.28");
    assert_eq!(decimal_bytes_to_string(&[0x00, 0x00, 0x05], 2), "0.05");
    assert_eq!(decimal_bytes_to_string(&[0x01, 0x00], 0), "256");
    assert_eq!(decimal_bytes_to_string(&[0xff, 0x00], 0), "-256");
    assert_eq!(decimal_bytes_to_string(&[0x00], 2), "0.00");
}

fn put_varint(output: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        output.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    output.push(value as u8);
}

fn put_uint_field(output: &mut Vec<u8>, field: u64, value: u64) {
    put_varint(output, field << 3);
    put_varint(output, value);
}

fn put_bytes_field(output: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    put_varint(output, (field << 3) | 2);
    put_varint(output, bytes.len() as u64);
    output.extend_from_slice(bytes);
}

fn build_orc(header_length: u64, stripe_statistics_length: u64, magic: &str) -> Vec<u8> {
    let mut footer = Vec::new();
    put_uint_field(&mut footer, 1, header_length);
    let mut postscript = Vec::new();
    put_uint_field(&mut postscript, 1, footer.len() as u64);
    put_uint_field(&mut postscript, 2, 0);
    put_uint_field(&mut postscript, 5, 0);
    if stripe_statistics_length != 0 {
        put_uint_field(&mut postscript, 7, stripe_statistics_length);
    }
    put_bytes_field(&mut postscript, 8000, magic.as_bytes());
    let mut bytes = b"ORC".to_vec();
    bytes.extend_from_slice(&footer);
    bytes.extend_from_slice(&postscript);
    bytes.push(postscript.len() as u8);
    bytes
}

fn orc_compressed_block(raw: &[u8]) -> Vec<u8> {
    let header = (raw.len() as u32) << 1;
    let mut block = Vec::with_capacity(3 + raw.len());
    block.push(header as u8);
    block.push((header >> 8) as u8);
    block.push((header >> 16) as u8);
    block.extend_from_slice(raw);
    block
}

fn build_compressed_orc(compression: u64, footer_block: &[u8]) -> Vec<u8> {
    let mut postscript = Vec::new();
    put_uint_field(&mut postscript, 1, footer_block.len() as u64);
    put_uint_field(&mut postscript, 2, compression);
    put_uint_field(&mut postscript, 5, 0);
    put_bytes_field(&mut postscript, 8000, b"ORC");
    let mut bytes = b"ORC".to_vec();
    bytes.extend_from_slice(footer_block);
    bytes.extend_from_slice(&postscript);
    bytes.push(postscript.len() as u8);
    bytes
}

#[test]
fn parses_orc_and_rejects_invalid_lengths_and_magic() {
    let valid = build_orc(3, 0, "ORC");
    let parsed = parse_orc(&valid).unwrap();
    assert_eq!(parsed["stripe_region_bytes"], 0);
    assert_eq!(parsed["footer"]["header_length"], 3);
    assert_eq!(parsed["postscript"]["magic"], "ORC");

    assert!(parse_orc(&build_orc(3, 0, "BAD")).is_err());
    assert!(parse_orc(&build_orc(4, 0, "ORC")).is_err());
    assert!(parse_orc(&build_orc(2, 0, "ORC")).is_err());
    assert!(parse_orc(&build_orc(3, 1, "ORC")).is_err());

    let mut truncated = valid;
    truncated.pop();
    assert!(parse_orc(&truncated).is_err());
}

#[test]
fn orc_rejects_decompression_bombs() {
    let mut snappy_raw = Vec::new();
    put_varint(
        &mut snappy_raw,
        u64::try_from(MAX_ORC_DECOMPRESSED_BYTES).unwrap() + 1,
    );
    let snappy_file = build_compressed_orc(2, &orc_compressed_block(&snappy_raw));
    let error = parse_orc(&snappy_file).unwrap_err();
    assert!(error.contains("size limit"), "{error}");

    use flate2::write::DeflateEncoder;
    use std::io::Write as _;
    let mut encoder = DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    let zeros = vec![0u8; 1024 * 1024];
    let mut remaining = MAX_ORC_DECOMPRESSED_BYTES + 1;
    while remaining > 0 {
        let count = remaining.min(zeros.len());
        encoder.write_all(&zeros[..count]).unwrap();
        remaining -= count;
    }
    let compressed = encoder.finish().unwrap();
    let zlib_file = build_compressed_orc(1, &orc_compressed_block(&compressed));
    let error = parse_orc(&zlib_file).unwrap_err();
    assert!(error.contains("size limit"), "{error}");
}
