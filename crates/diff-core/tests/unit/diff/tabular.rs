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

#[test]
fn parses_orc_schema_statistics_stripes_and_row_indexes() {
    let path =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/tabular/old.orc");
    let bytes = std::fs::read(path).unwrap();
    let parsed = parse_orc(&bytes).unwrap();

    assert_eq!(parsed["number_of_rows"], 3);
    assert_eq!(parsed["row_index_stride"], 10000);
    assert_eq!(parsed["details_truncated"], false);
    assert_eq!(parsed["types"][0]["kind"], "STRUCT");
    assert_eq!(
        parsed["types"][0]["field_names"],
        json!(["id", "name", "score"])
    );
    assert_eq!(parsed["types"][1]["kind"], "INT");
    assert_eq!(parsed["types"][2]["kind"], "STRING");
    assert_eq!(parsed["types"][3]["kind"], "DOUBLE");
    assert_eq!(parsed["columns"][1]["path"], "$.id");
    assert_eq!(parsed["columns"][2]["path"], "$.name");
    assert_eq!(parsed["columns"][3]["path"], "$.score");

    assert_eq!(parsed["file_statistics"][1]["path"], "$.id");
    assert_eq!(parsed["file_statistics"][1]["number_of_values"], 3);
    assert_eq!(
        parsed["file_statistics"][1]["integer_statistics"]["minimum"],
        1
    );
    assert_eq!(
        parsed["file_statistics"][1]["integer_statistics"]["maximum"],
        3
    );
    assert_eq!(parsed["file_statistics"][1]["integer_statistics"]["sum"], 6);
    assert_eq!(
        parsed["file_statistics"][2]["string_statistics"]["minimum"],
        "alpha"
    );
    assert_eq!(
        parsed["file_statistics"][2]["string_statistics"]["maximum"],
        "gamma"
    );
    assert_eq!(
        parsed["file_statistics"][3]["double_statistics"]["minimum"],
        10.0
    );
    assert_eq!(
        parsed["stripe_statistics"][0][1]["integer_statistics"]["maximum"],
        3
    );

    let stripe = &parsed["stripes"][0];
    assert_eq!(stripe["offset"], 3);
    assert_eq!(stripe["index_length"], 104);
    assert_eq!(stripe["data_length"], 48);
    assert_eq!(stripe["footer_length"], 65);
    assert_eq!(stripe["number_of_rows"], 3);
    assert_eq!(stripe["footer"]["writer_timezone"], "UTC");
    let streams = stripe["footer"]["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 8);
    assert_eq!(streams[0]["kind"], "ROW_INDEX");
    assert_eq!(streams[0]["column"], 0);
    assert_eq!(streams[0]["offset"], 3);
    assert_eq!(streams[0]["length"], 11);
    assert_eq!(streams[0]["section"], "index");
    assert_eq!(streams[4]["kind"], "DATA");
    assert_eq!(streams[4]["section"], "data");
    let encodings = stripe["footer"]["encodings"].as_array().unwrap();
    assert_eq!(encodings.len(), 4);
    assert_eq!(encodings[0]["kind"], "DIRECT");
    assert_eq!(encodings[1]["kind"], "DIRECT_V2");

    let row_index = stripe["row_index"].as_array().unwrap();
    assert_eq!(row_index.len(), 4);
    let id_index = row_index
        .iter()
        .find(|entry| entry["column"] == 1)
        .expect("id row index");
    assert_eq!(id_index["column_path"], "$.id");
    assert_eq!(id_index["groups"][0]["positions"], json!([0, 0, 0]));
    assert_eq!(
        id_index["groups"][0]["statistics"]["integer_statistics"]["minimum"],
        1
    );
    assert_eq!(
        id_index["groups"][0]["statistics"]["integer_statistics"]["maximum"],
        3
    );

    let new_path =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/tabular/new.orc");
    let new_bytes = std::fs::read(new_path).unwrap();
    let new_parsed = parse_orc(&new_bytes).unwrap();
    assert_ne!(
        parsed["file_statistics"][1]["integer_statistics"]["maximum"],
        new_parsed["file_statistics"][1]["integer_statistics"]["maximum"]
    );
}

fn build_orc_from_footer(footer: &[u8], stripe_region: &[u8]) -> Vec<u8> {
    let mut postscript = Vec::new();
    put_uint_field(&mut postscript, 1, footer.len() as u64);
    put_uint_field(&mut postscript, 2, 0);
    put_uint_field(&mut postscript, 5, 0);
    put_bytes_field(&mut postscript, 8000, b"ORC");
    let mut bytes = b"ORC".to_vec();
    bytes.extend_from_slice(stripe_region);
    bytes.extend_from_slice(footer);
    bytes.extend_from_slice(&postscript);
    bytes.push(postscript.len() as u8);
    bytes
}

fn put_message_field(output: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    put_bytes_field(output, field, bytes);
}

#[test]
fn orc_validates_stripe_layout_and_schema_references() {
    let mut stripe = Vec::new();
    put_uint_field(&mut stripe, 1, 3);
    put_uint_field(&mut stripe, 2, 4);
    put_uint_field(&mut stripe, 3, 0);
    put_uint_field(&mut stripe, 4, 0);
    let mut footer = Vec::new();
    put_uint_field(&mut footer, 1, 3);
    put_message_field(&mut footer, 3, &stripe);
    let error = parse_orc(&build_orc_from_footer(&footer, &[0; 4])).unwrap_err();
    assert!(error.contains("stream sizes"), "{error}");

    // A schema type that references a missing subtype is rejected.
    let mut bad_type = Vec::new();
    put_uint_field(&mut bad_type, 1, 12);
    put_bytes_field(&mut bad_type, 2, &[5]);
    let mut footer = Vec::new();
    put_uint_field(&mut footer, 1, 3);
    put_message_field(&mut footer, 4, &bad_type);
    let error = parse_orc(&build_orc_from_footer(&footer, &[])).unwrap_err();
    assert!(error.contains("out-of-range subtype"), "{error}");

    // A stripe footer with no streams for a zero-length index/data region is
    // valid, and its empty row index is tolerated.
    let mut stream = Vec::new();
    put_uint_field(&mut stream, 1, 6);
    put_uint_field(&mut stream, 2, 0);
    put_uint_field(&mut stream, 3, 0);
    let mut stripe_info = Vec::new();
    put_uint_field(&mut stripe_info, 1, 3);
    put_uint_field(&mut stripe_info, 2, 0);
    put_uint_field(&mut stripe_info, 3, 0);
    put_uint_field(&mut stripe_info, 4, stream.len() as u64 + 2);
    let mut stripe_footer = Vec::new();
    put_message_field(&mut stripe_footer, 1, &stream);
    let mut footer = Vec::new();
    put_uint_field(&mut footer, 1, 3);
    put_message_field(&mut footer, 3, &stripe_info);
    let valid = build_orc_from_footer(&footer, &stripe_footer);
    let parsed = parse_orc(&valid).unwrap();
    assert_eq!(
        parsed["stripes"][0]["footer"]["streams"][0]["kind"],
        "ROW_INDEX"
    );
    assert_eq!(parsed["stripes"][0]["row_index"][0]["groups"], json!([]));
}

fn write_parquet_int32_groups(groups: &[&[i32]]) -> Vec<u8> {
    use parquet::data_type::Int32Type;
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;
    use std::sync::Arc;

    let schema = Arc::new(parse_message_type("message schema { required INT32 id; }").unwrap());
    let mut buffer = Vec::new();
    let mut writer = SerializedFileWriter::new(&mut buffer, schema, Arc::default()).unwrap();
    for values in groups {
        let mut row_group = writer.next_row_group().unwrap();
        let mut column = row_group.next_column().unwrap().unwrap();
        column
            .typed::<Int32Type>()
            .write_batch(values, None, None)
            .unwrap();
        column.close().unwrap();
        row_group.close().unwrap();
    }
    writer.close().unwrap();
    buffer
}

#[test]
fn parses_parquet_all_row_groups_beyond_the_old_sample_cap() {
    let values: Vec<i32> = (0..2500).collect();
    let group_refs: Vec<&[i32]> = values.chunks(500).collect();
    let file = write_parquet_int32_groups(&group_refs);
    let parsed = parse_parquet(&file).unwrap();
    assert_eq!(parsed["num_rows"], 2500);
    assert_eq!(parsed["row_group_count"], 5);
    assert_eq!(parsed["rows_truncated"], false);
    let rows = parsed["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2500);
    assert_eq!(rows[2499]["id"], 2499);

    let mut changed = values.clone();
    changed[2499] = 9999;
    let changed_refs: Vec<&[i32]> = changed.chunks(500).collect();
    let changed_file = write_parquet_int32_groups(&changed_refs);
    let changed_parsed = parse_parquet(&changed_file).unwrap();
    assert_eq!(changed_parsed["rows"][2499]["id"], 9999);

    let limited = parse_parquet_bounded(&file, 3, u64::MAX, None).unwrap();
    assert_eq!(limited["rows"].as_array().unwrap().len(), 3);
    assert_eq!(limited["rows_truncated"], true);
    let limited = parse_parquet_bounded(&file, 2500, 64, None).unwrap();
    assert_eq!(limited["rows_truncated"], true);
    assert!(limited["rows"].as_array().unwrap().len() < 2500);
}

fn write_avro_long_records(values: &[i64], batch: usize) -> Vec<u8> {
    use apache_avro::types::{Record, Value as AvroValue};
    use apache_avro::{Schema, Writer};

    let schema = Schema::parse_str(
        r#"{"type":"record","name":"Row","fields":[{"name":"id","type":"long"}]}"#,
    )
    .unwrap();
    let mut writer = Writer::new(&schema, Vec::new()).unwrap();
    for (index, value) in values.iter().enumerate() {
        let mut record = Record::new(&schema).unwrap();
        record.put("id", AvroValue::Long(*value));
        writer.append_value(record).unwrap();
        if (index + 1) % batch == 0 {
            writer.flush().unwrap();
        }
    }
    writer.flush().unwrap();
    writer.into_inner().unwrap()
}

#[test]
fn parses_avro_multiple_blocks_beyond_the_old_sample_cap() {
    let values: Vec<i64> = (0..2500).collect();
    let file = write_avro_long_records(&values, 500);
    let parsed = parse_avro(&file).unwrap();
    assert_eq!(parsed["rows_truncated"], false);
    let rows = parsed["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2500);
    assert_eq!(rows[2499]["id"], 2499);

    let mut changed = values.clone();
    changed[2499] = 9999;
    let changed_file = write_avro_long_records(&changed, 137);
    let changed_parsed = parse_avro(&changed_file).unwrap();
    assert_eq!(changed_parsed["rows"][2499]["id"], 9999);

    let limited = parse_avro_bounded(&file, 3, u64::MAX, None).unwrap();
    assert_eq!(limited["rows"].as_array().unwrap().len(), 3);
    assert_eq!(limited["rows_truncated"], true);
    let limited = parse_avro_bounded(&file, 2500, 64, None).unwrap();
    assert_eq!(limited["rows_truncated"], true);
    assert!(limited["rows"].as_array().unwrap().len() < 2500);
}
