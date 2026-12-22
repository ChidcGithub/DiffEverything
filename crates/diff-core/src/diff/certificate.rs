use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

const MAX_CERT_BYTES: usize = 8 * 1024 * 1024;
const MAX_INPUT_BYTES: usize = 2 * MAX_CERT_BYTES;
const MAX_PEM_BLOCKS: usize = 1024;
const MAX_DEPTH: usize = 32;
const MAX_OID_BYTES: usize = 256;
const MAX_OID_ARCS: usize = 128;

const CLASS_UNIVERSAL: u8 = 0;
const CLASS_CONTEXT: u8 = 2;

/// Parse one or more X.509 certificates from PEM or raw DER.
///
/// PEM input may contain one or more `CERTIFICATE` blocks (other harmless PEM
/// blocks are ignored); raw DER input may contain exactly one Certificate.
/// Both forms return the same shape: `{"certificates": [ ... ]}`.
pub fn parse_certificate(bytes: &[u8]) -> Result<Value, String> {
    if bytes.is_empty() {
        return Err("empty certificate input".to_string());
    }
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(format!("certificate input exceeds {MAX_INPUT_BYTES} bytes"));
    }

    let Some(ders) = extract_pem_certificates(bytes)? else {
        let certificate = parse_certificate_der(bytes)?;
        let mut root = Map::new();
        root.insert("certificates".to_string(), Value::Array(vec![certificate]));
        return Ok(Value::Object(root));
    };

    let mut certificates = Vec::with_capacity(ders.len());
    for der in ders {
        certificates.push(parse_certificate_der(&der)?);
    }
    let mut root = Map::new();
    root.insert("certificates".to_string(), Value::Array(certificates));
    Ok(Value::Object(root))
}

fn parse_certificate_der(der: &[u8]) -> Result<Value, String> {
    if der.is_empty() {
        return Err("empty certificate data".to_string());
    }
    if der.len() > MAX_CERT_BYTES {
        return Err(format!("certificate exceeds {MAX_CERT_BYTES} bytes"));
    }

    let mut top = DerReader::new(der);
    let cert_tlv = top.read_tlv(0)?;
    top.finish()?;

    let mut cert_reader = sequence_reader(cert_tlv, "Certificate")?;
    let tbs_tlv = cert_reader.read_tlv(1)?;
    let signature_algorithm_tlv = cert_reader.read_tlv(1)?;
    let signature_value_tlv = cert_reader.read_tlv(1)?;
    cert_reader.finish()?;

    let mut model = parse_tbs_certificate(tbs_tlv, 1)?;
    let signature_algorithm = parse_algorithm_identifier(signature_algorithm_tlv, 1)?;
    let (signature_value, _) = parse_bit_string(signature_value_tlv, "signatureValue")?;
    if signature_value.is_empty() {
        return Err("empty certificate signature value".to_string());
    }

    let model_map = model
        .as_object_mut()
        .ok_or_else(|| "internal certificate model error".to_string())?;
    model_map.insert("signature_algorithm".to_string(), signature_algorithm);
    model_map.insert(
        "sha256".to_string(),
        Value::String(hex(&Sha256::digest(der))),
    );
    Ok(model)
}

fn parse_tbs_certificate(tlv: Tlv<'_>, depth: usize) -> Result<Value, String> {
    let mut reader = sequence_reader(tlv, "TBSCertificate")?;

    let first = reader.read_tlv(depth + 1)?;
    let (version, serial_tlv) =
        if first.class == CLASS_CONTEXT && first.constructed && first.number == 0 {
            let mut version_reader = DerReader::new(first.content);
            let version_tlv = version_reader.read_tlv(depth + 2)?;
            version_reader.finish()?;
            let version_value = parse_unsigned_integer(version_tlv, "certificate version")?;
            if version_value > 2 {
                return Err(format!(
                    "unsupported X.509 certificate version {version_value}"
                ));
            }
            let serial_tlv = reader.read_tlv(depth + 1)?;
            (version_value, serial_tlv)
        } else {
            (0u64, first)
        };

    let serial_number = parse_serial_number(serial_tlv)?;

    let tbs_signature_tlv = reader.read_tlv(depth + 1)?;
    parse_algorithm_identifier(tbs_signature_tlv, depth + 1)?;

    let issuer_tlv = reader.read_tlv(depth + 1)?;
    let issuer = parse_name(issuer_tlv, depth + 1)?;

    let validity_tlv = reader.read_tlv(depth + 1)?;
    let (not_before, not_after) = parse_validity(validity_tlv, depth + 1)?;

    let subject_tlv = reader.read_tlv(depth + 1)?;
    let subject = parse_name(subject_tlv, depth + 1)?;

    let spki_tlv = reader.read_tlv(depth + 1)?;
    let (public_key_algorithm, public_key_bits, public_key_sha256) =
        parse_subject_public_key_info(spki_tlv, depth + 1)?;

    let mut extensions = Vec::new();
    // 0: nothing optional seen, 1: issuerUniqueID, 2: subjectUniqueID, 3: extensions
    let mut stage = 0u8;
    while !reader.is_empty() {
        let next = reader.read_tlv(depth + 1)?;
        match (next.class, next.constructed, next.number) {
            (CLASS_CONTEXT, false, 1) if stage < 1 => {
                validate_bit_string_content(next.content, "issuerUniqueID")?;
                stage = 1;
            }
            (CLASS_CONTEXT, false, 2) if stage <= 1 => {
                validate_bit_string_content(next.content, "subjectUniqueID")?;
                stage = 2;
            }
            (CLASS_CONTEXT, true, 3) if stage <= 2 => {
                extensions = parse_extensions(next, depth + 1)?;
                stage = 3;
            }
            _ => {
                return Err(format!(
                    "unexpected field in TBSCertificate (class {} constructed {} number {})",
                    next.class, next.constructed, next.number
                ));
            }
        }
    }

    let mut model = Map::new();
    model.insert("version".to_string(), Value::Number(version.into()));
    model.insert("serial_number".to_string(), Value::String(serial_number));
    model.insert("issuer".to_string(), Value::String(issuer));
    model.insert("subject".to_string(), Value::String(subject));

    let mut validity = Map::new();
    validity.insert("not_before".to_string(), Value::String(not_before));
    validity.insert("not_after".to_string(), Value::String(not_after));
    model.insert("validity".to_string(), Value::Object(validity));

    model.insert("public_key_algorithm".to_string(), public_key_algorithm);
    model.insert(
        "public_key_bits".to_string(),
        Value::Number(public_key_bits.into()),
    );
    model.insert(
        "subject_public_key_bits".to_string(),
        Value::Number(public_key_bits.into()),
    );
    model.insert(
        "subject_public_key_sha256".to_string(),
        Value::String(public_key_sha256),
    );
    model.insert("extensions".to_string(), Value::Array(extensions));
    Ok(Value::Object(model))
}

fn parse_serial_number(tlv: Tlv<'_>) -> Result<String, String> {
    expect_tag(tlv, CLASS_UNIVERSAL, false, 2, "serialNumber")?;
    let content = tlv.content;
    if content.is_empty() {
        return Err("empty certificate serial number".to_string());
    }
    if content[0] & 0x80 == 0 {
        let start = content
            .iter()
            .position(|byte| *byte != 0)
            .unwrap_or(content.len());
        if start == content.len() {
            Ok("00".to_string())
        } else {
            Ok(hex(&content[start..]))
        }
    } else {
        // Two's-complement magnitude of a negative integer, prefixed with '-'.
        let mut magnitude = content.to_vec();
        for byte in &mut magnitude {
            *byte = !*byte;
        }
        let mut carry = true;
        for byte in magnitude.iter_mut().rev() {
            if carry {
                let (value, overflow) = byte.overflowing_add(1);
                *byte = value;
                carry = overflow;
            }
        }
        let start = magnitude
            .iter()
            .position(|byte| *byte != 0)
            .unwrap_or(magnitude.len());
        let digits = if start == magnitude.len() {
            "00".to_string()
        } else {
            hex(&magnitude[start..])
        };
        Ok(format!("-{digits}"))
    }
}

fn parse_unsigned_integer(tlv: Tlv<'_>, what: &str) -> Result<u64, String> {
    expect_tag(tlv, CLASS_UNIVERSAL, false, 2, what)?;
    let content = tlv.content;
    if content.is_empty() {
        return Err(format!("empty ASN.1 INTEGER for {what}"));
    }
    if content[0] & 0x80 != 0 {
        return Err(format!("negative ASN.1 INTEGER for {what}"));
    }
    let start = content
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(content.len());
    let significant = &content[start..];
    if significant.len() > 8 {
        return Err(format!("ASN.1 INTEGER too large for {what}"));
    }
    let mut value = 0u64;
    for byte in significant {
        value = (value << 8) | u64::from(*byte);
    }
    Ok(value)
}

fn parse_boolean_value(content: &[u8]) -> Result<bool, String> {
    if content.len() != 1 {
        return Err("invalid ASN.1 BOOLEAN length".to_string());
    }
    match content[0] {
        0x00 => Ok(false),
        0xff => Ok(true),
        _ => Err("invalid DER BOOLEAN value".to_string()),
    }
}

fn parse_validity(tlv: Tlv<'_>, depth: usize) -> Result<(String, String), String> {
    let mut reader = sequence_reader(tlv, "Validity")?;
    let not_before_tlv = reader.read_tlv(depth + 1)?;
    let not_after_tlv = reader.read_tlv(depth + 1)?;
    reader.finish()?;
    Ok((parse_time(not_before_tlv)?, parse_time(not_after_tlv)?))
}

fn parse_time(tlv: Tlv<'_>) -> Result<String, String> {
    match (tlv.class, tlv.constructed, tlv.number) {
        (CLASS_UNIVERSAL, false, 23) => parse_utc_time(tlv.content),
        (CLASS_UNIVERSAL, false, 24) => parse_generalized_time(tlv.content),
        _ => Err(format!(
            "invalid ASN.1 time tag in validity (class {} constructed {} number {})",
            tlv.class, tlv.constructed, tlv.number
        )),
    }
}

fn parse_utc_time(content: &[u8]) -> Result<String, String> {
    if content.len() != 13 || content[12] != b'Z' {
        return Err("invalid UTCTime: expected YYMMDDHHMMSSZ".to_string());
    }
    let digits = &content[..12];
    let yy = digits_u32(digits, 0, 2, "UTCTime year")?;
    let year = if yy <= 49 { 2000 + yy } else { 1900 + yy };
    let month = digits_u32(digits, 2, 2, "UTCTime month")?;
    let day = digits_u32(digits, 4, 2, "UTCTime day")?;
    let hour = digits_u32(digits, 6, 2, "UTCTime hour")?;
    let minute = digits_u32(digits, 8, 2, "UTCTime minute")?;
    let second = digits_u32(digits, 10, 2, "UTCTime second")?;
    validate_datetime(year, month, day, hour, minute, second)?;
    Ok(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

fn parse_generalized_time(content: &[u8]) -> Result<String, String> {
    if content.len() < 15 || content[content.len() - 1] != b'Z' {
        return Err("invalid GeneralizedTime: expected YYYYMMDDHHMMSS[.fraction]Z".to_string());
    }
    let body = &content[..content.len() - 1];
    if body.len() < 14 {
        return Err("invalid GeneralizedTime: value too short".to_string());
    }
    let year = digits_u32(body, 0, 4, "GeneralizedTime year")?;
    let month = digits_u32(body, 4, 2, "GeneralizedTime month")?;
    let day = digits_u32(body, 6, 2, "GeneralizedTime day")?;
    let hour = digits_u32(body, 8, 2, "GeneralizedTime hour")?;
    let minute = digits_u32(body, 10, 2, "GeneralizedTime minute")?;
    let second = digits_u32(body, 12, 2, "GeneralizedTime second")?;
    validate_datetime(year, month, day, hour, minute, second)?;
    let fraction = if body.len() == 14 {
        None
    } else {
        if body[14] != b'.' || body.len() == 15 {
            return Err("invalid GeneralizedTime fraction".to_string());
        }
        let digits = &body[15..];
        if !digits.iter().all(u8::is_ascii_digit) {
            return Err("invalid GeneralizedTime fractional digits".to_string());
        }
        Some(
            std::str::from_utf8(digits)
                .map_err(|_| "invalid GeneralizedTime fraction".to_string())?,
        )
    };
    match fraction {
        Some(fraction) => Ok(format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{fraction}Z"
        )),
        None => Ok(format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
        )),
    }
}

fn digits_u32(bytes: &[u8], start: usize, len: usize, what: &str) -> Result<u32, String> {
    let end = start
        .checked_add(len)
        .ok_or_else(|| format!("invalid {what}"))?;
    let slice = bytes
        .get(start..end)
        .ok_or_else(|| format!("truncated {what}"))?;
    let mut value = 0u32;
    for byte in slice {
        if !byte.is_ascii_digit() {
            return Err(format!("non-digit in {what}"));
        }
        value = value * 10 + u32::from(byte - b'0');
    }
    Ok(value)
}

fn validate_datetime(
    year: u32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> Result<(), String> {
    if !(1..=12).contains(&month) {
        return Err(format!("invalid month {month} in certificate time"));
    }
    let leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => 0,
    };
    if day == 0 || day > days_in_month {
        return Err(format!("invalid day {day} in certificate time"));
    }
    if hour > 23 || minute > 59 || second > 59 {
        return Err("invalid time of day in certificate time".to_string());
    }
    Ok(())
}

fn parse_name(tlv: Tlv<'_>, depth: usize) -> Result<String, String> {
    let mut reader = sequence_reader(tlv, "Name")?;
    let mut rdns = Vec::new();
    while !reader.is_empty() {
        let rdn = reader.read_tlv(depth + 1)?;
        expect_tag(rdn, CLASS_UNIVERSAL, true, 17, "RelativeDistinguishedName")?;
        let mut rdn_reader = DerReader::new(rdn.content);
        if rdn_reader.is_empty() {
            return Err("empty RelativeDistinguishedName".to_string());
        }
        let mut attributes = Vec::new();
        while !rdn_reader.is_empty() {
            let atv = rdn_reader.read_tlv(depth + 2)?;
            let mut atv_reader = sequence_reader(atv, "AttributeTypeAndValue")?;
            let oid_tlv = atv_reader.read_tlv(depth + 3)?;
            let oid = decode_oid_tlv(oid_tlv, "name attribute OID")?;
            let value_tlv = atv_reader.read_tlv(depth + 3)?;
            atv_reader.finish()?;
            let label = attribute_name(&oid).map(str::to_string).unwrap_or(oid);
            let value = escape_dn_value(&decode_directory_string(value_tlv)?);
            attributes.push(format!("{label}={value}"));
        }
        rdns.push(attributes.join("+"));
    }
    Ok(rdns.join(", "))
}

fn decode_directory_string(tlv: Tlv<'_>) -> Result<String, String> {
    if tlv.class != CLASS_UNIVERSAL || tlv.constructed {
        return Ok(hex(tlv.raw));
    }
    match tlv.number {
        12 => std::str::from_utf8(tlv.content)
            .map(str::to_string)
            .map_err(|_| "invalid UTF-8 in certificate UTF8String".to_string()),
        18 => {
            if !tlv
                .content
                .iter()
                .all(|byte| byte.is_ascii_digit() || *byte == b' ')
            {
                return Err("invalid NumericString in certificate name".to_string());
            }
            std::str::from_utf8(tlv.content)
                .map(str::to_string)
                .map_err(|_| "invalid NumericString in certificate name".to_string())
        }
        19 => {
            if !tlv
                .content
                .iter()
                .all(|byte| is_printable_string_byte(*byte))
            {
                return Err("invalid PrintableString in certificate name".to_string());
            }
            std::str::from_utf8(tlv.content)
                .map(str::to_string)
                .map_err(|_| "invalid PrintableString in certificate name".to_string())
        }
        20 | 27 => Ok(tlv.content.iter().map(|byte| char::from(*byte)).collect()),
        22 => {
            if !tlv.content.is_ascii() {
                return Err("invalid IA5String in certificate name".to_string());
            }
            std::str::from_utf8(tlv.content)
                .map(str::to_string)
                .map_err(|_| "invalid IA5String in certificate name".to_string())
        }
        26 => {
            if !tlv.content.iter().all(|byte| (0x20..=0x7e).contains(byte)) {
                return Err("invalid VisibleString in certificate name".to_string());
            }
            std::str::from_utf8(tlv.content)
                .map(str::to_string)
                .map_err(|_| "invalid VisibleString in certificate name".to_string())
        }
        28 => decode_universal_string(tlv.content),
        30 => decode_bmp_string(tlv.content),
        _ => Ok(hex(tlv.content)),
    }
}

fn is_printable_string_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b' ' | b'\'' | b'(' | b')' | b'+' | b',' | b'-' | b'.' | b'/' | b':' | b'=' | b'?'
        )
}

fn decode_bmp_string(bytes: &[u8]) -> Result<String, String> {
    if !bytes.len().is_multiple_of(2) {
        return Err("invalid BMPString length".to_string());
    }
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.as_chunks::<2>().0 {
        units.push(u16::from_be_bytes([chunk[0], chunk[1]]));
    }
    let mut output = String::new();
    for decoded in char::decode_utf16(units) {
        output.push(decoded.map_err(|_| "invalid UTF-16 in certificate BMPString".to_string())?);
    }
    Ok(output)
}

fn decode_universal_string(bytes: &[u8]) -> Result<String, String> {
    if !bytes.len().is_multiple_of(4) {
        return Err("invalid UniversalString length".to_string());
    }
    let mut output = String::new();
    for chunk in bytes.as_chunks::<4>().0 {
        let code = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let character = char::from_u32(code)
            .ok_or_else(|| "invalid UTF-32 in certificate UniversalString".to_string())?;
        output.push(character);
    }
    Ok(output)
}

fn escape_dn_value(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut output = String::with_capacity(value.len());
    for (index, &ch) in chars.iter().enumerate() {
        let escape = matches!(ch, ',' | '+' | '"' | '\\' | '<' | '>' | ';')
            || (index == 0 && (ch == ' ' || ch == '#'))
            || (index + 1 == chars.len() && ch == ' ');
        if escape {
            output.push('\\');
        }
        output.push(ch);
    }
    output
}

fn parse_subject_public_key_info(
    tlv: Tlv<'_>,
    depth: usize,
) -> Result<(Value, u64, String), String> {
    let mut reader = sequence_reader(tlv, "SubjectPublicKeyInfo")?;
    let algorithm_tlv = reader.read_tlv(depth + 1)?;
    let algorithm = parse_algorithm_identifier(algorithm_tlv, depth + 1)?;
    let key_tlv = reader.read_tlv(depth + 1)?;
    reader.finish()?;
    let (key_bytes, bit_length) = parse_bit_string(key_tlv, "subjectPublicKey")?;
    let key_sha256 = hex(&Sha256::digest(key_bytes));
    Ok((algorithm, bit_length, key_sha256))
}

fn parse_bit_string<'a>(tlv: Tlv<'a>, what: &str) -> Result<(&'a [u8], u64), String> {
    expect_tag(tlv, CLASS_UNIVERSAL, false, 3, what)?;
    let content = tlv.content;
    validate_bit_string_content(content, what)?;
    let unused = content[0];
    let data = &content[1..];
    let bit_length = (data.len() as u64)
        .checked_mul(8)
        .and_then(|bits| bits.checked_sub(u64::from(unused)))
        .ok_or_else(|| format!("invalid BIT STRING length for {what}"))?;
    Ok((data, bit_length))
}

fn validate_bit_string_content(content: &[u8], what: &str) -> Result<(), String> {
    let Some((&unused, data)) = content.split_first() else {
        return Err(format!("empty BIT STRING for {what}"));
    };
    if unused > 7 {
        return Err(format!(
            "invalid BIT STRING unused bits {unused} for {what}"
        ));
    }
    if data.is_empty() && unused != 0 {
        return Err(format!(
            "invalid BIT STRING with unused bits but no data for {what}"
        ));
    }
    if unused > 0 {
        let last = *data
            .last()
            .ok_or_else(|| format!("empty BIT STRING for {what}"))?;
        let mask = (1u8 << unused) - 1;
        if last & mask != 0 {
            return Err(format!("non-zero BIT STRING padding bits for {what}"));
        }
    }
    Ok(())
}

fn parse_algorithm_identifier(tlv: Tlv<'_>, depth: usize) -> Result<Value, String> {
    let mut reader = sequence_reader(tlv, "AlgorithmIdentifier")?;
    let oid_tlv = reader.read_tlv(depth + 1)?;
    let oid = decode_oid_tlv(oid_tlv, "algorithm OID")?;
    let mut object = Map::new();
    if let Some(name) = algorithm_name(&oid) {
        object.insert("name".to_string(), Value::String(name.to_string()));
    }
    object.insert("oid".to_string(), Value::String(oid));
    if !reader.is_empty() {
        let parameter_tlv = reader.read_tlv(depth + 1)?;
        object.insert(
            "parameters".to_string(),
            decode_algorithm_parameter(parameter_tlv)?,
        );
    }
    reader.finish()?;
    Ok(Value::Object(object))
}

fn decode_algorithm_parameter(tlv: Tlv<'_>) -> Result<Value, String> {
    if tlv.class == CLASS_UNIVERSAL && !tlv.constructed && tlv.number == 5 {
        if !tlv.content.is_empty() {
            return Err("invalid ASN.1 NULL length".to_string());
        }
        return Ok(Value::Null);
    }
    if tlv.class == CLASS_UNIVERSAL && !tlv.constructed && tlv.number == 6 {
        let oid = decode_oid_content(tlv.content)?;
        let mut object = Map::new();
        if let Some(name) = algorithm_name(&oid) {
            object.insert("name".to_string(), Value::String(name.to_string()));
        }
        object.insert("oid".to_string(), Value::String(oid));
        return Ok(Value::Object(object));
    }
    if tlv.class == CLASS_UNIVERSAL && !tlv.constructed && tlv.number == 2 {
        let mut object = Map::new();
        object.insert("integer".to_string(), Value::String(hex(tlv.content)));
        return Ok(Value::Object(object));
    }
    if tlv.class == CLASS_UNIVERSAL && !tlv.constructed && tlv.number == 1 {
        return Ok(Value::Bool(parse_boolean_value(tlv.content)?));
    }
    let mut object = Map::new();
    object.insert(
        "len".to_string(),
        Value::Number((tlv.content.len() as u64).into()),
    );
    object.insert(
        "sha256".to_string(),
        Value::String(hex(&Sha256::digest(tlv.raw))),
    );
    Ok(Value::Object(object))
}

fn parse_extensions(tlv: Tlv<'_>, depth: usize) -> Result<Vec<Value>, String> {
    expect_tag(tlv, CLASS_CONTEXT, true, 3, "extensions")?;
    let mut outer = DerReader::new(tlv.content);
    let sequence_tlv = outer.read_tlv(depth + 1)?;
    outer.finish()?;
    let mut reader = sequence_reader(sequence_tlv, "Extensions")?;
    let mut extensions = Vec::new();
    while !reader.is_empty() {
        let extension_tlv = reader.read_tlv(depth + 2)?;
        let mut extension_reader = sequence_reader(extension_tlv, "Extension")?;
        let oid_tlv = extension_reader.read_tlv(depth + 3)?;
        let oid = decode_oid_tlv(oid_tlv, "extension OID")?;
        let mut next = extension_reader.read_tlv(depth + 3)?;
        let critical = if next.class == CLASS_UNIVERSAL && !next.constructed && next.number == 1 {
            let value = parse_boolean_value(next.content)?;
            next = extension_reader.read_tlv(depth + 3)?;
            value
        } else {
            false
        };
        expect_tag(
            next,
            CLASS_UNIVERSAL,
            false,
            4,
            "extension value OCTET STRING",
        )?;
        extension_reader.finish()?;
        let value = next.content;
        let mut object = Map::new();
        object.insert("oid".to_string(), Value::String(oid.clone()));
        if let Some(name) = extension_name(&oid) {
            object.insert("name".to_string(), Value::String(name.to_string()));
        }
        object.insert("critical".to_string(), Value::Bool(critical));
        object.insert(
            "value_len".to_string(),
            Value::Number((value.len() as u64).into()),
        );
        object.insert(
            "value_sha256".to_string(),
            Value::String(hex(&Sha256::digest(value))),
        );
        if let Some(parsed) = parse_extension_value(&oid, value) {
            object.insert("parsed".to_string(), parsed);
        }
        extensions.push(Value::Object(object));
    }
    Ok(extensions)
}

fn parse_extension_value(oid: &str, value: &[u8]) -> Option<Value> {
    match oid {
        "2.5.29.19" => parse_basic_constraints(value).ok(),
        "2.5.29.15" => parse_key_usage(value).ok(),
        "2.5.29.17" => parse_subject_alt_name(value).ok(),
        _ => None,
    }
}

fn parse_basic_constraints(value: &[u8]) -> Result<Value, String> {
    let mut top = DerReader::new(value);
    let sequence_tlv = top.read_tlv(0)?;
    top.finish()?;
    let mut reader = sequence_reader(sequence_tlv, "basicConstraints")?;
    let mut seen_ca = false;
    let mut ca = false;
    let mut path_len = None;
    while !reader.is_empty() {
        let next = reader.read_tlv(1)?;
        if path_len.is_some() {
            return Err("unexpected field after pathLenConstraint in basicConstraints".to_string());
        }
        if !seen_ca && next.class == CLASS_UNIVERSAL && !next.constructed && next.number == 1 {
            ca = parse_boolean_value(next.content)?;
            seen_ca = true;
        } else if next.class == CLASS_UNIVERSAL && !next.constructed && next.number == 2 {
            path_len = Some(parse_unsigned_integer(
                next,
                "basicConstraints pathLenConstraint",
            )?);
        } else {
            return Err("unexpected field in basicConstraints".to_string());
        }
    }
    let mut object = Map::new();
    object.insert("ca".to_string(), Value::Bool(ca));
    if let Some(path_len) = path_len {
        object.insert("path_len".to_string(), Value::Number(path_len.into()));
    }
    Ok(Value::Object(object))
}

fn parse_key_usage(value: &[u8]) -> Result<Value, String> {
    let mut top = DerReader::new(value);
    let bits_tlv = top.read_tlv(0)?;
    top.finish()?;
    let (data, bit_length) = parse_bit_string(bits_tlv, "keyUsage")?;
    const USAGES: [&str; 9] = [
        "digitalSignature",
        "nonRepudiation",
        "keyEncipherment",
        "dataEncipherment",
        "keyAgreement",
        "keyCertSign",
        "cRLSign",
        "encipherOnly",
        "decipherOnly",
    ];
    let mut usages = Vec::new();
    for index in 0..(bit_length as usize) {
        let byte = data[index / 8];
        if (byte >> (7 - (index % 8))) & 1 != 0
            && let Some(name) = USAGES.get(index)
        {
            usages.push(Value::String((*name).to_string()));
        }
    }
    Ok(Value::Array(usages))
}

fn parse_subject_alt_name(value: &[u8]) -> Result<Value, String> {
    let mut top = DerReader::new(value);
    let sequence_tlv = top.read_tlv(0)?;
    top.finish()?;
    let mut reader = sequence_reader(sequence_tlv, "subjectAltName")?;
    let mut names = Vec::new();
    while !reader.is_empty() {
        let general_name = reader.read_tlv(1)?;
        names.push(Value::String(format_general_name(general_name)?));
    }
    Ok(Value::Array(names))
}

fn format_general_name(tlv: Tlv<'_>) -> Result<String, String> {
    if tlv.class != CLASS_CONTEXT {
        return Ok(format!("other:{}", hex(tlv.raw)));
    }
    if tlv.number == 4 {
        if !tlv.constructed {
            return Err("invalid directoryName GeneralName".to_string());
        }
        let mut reader = DerReader::new(tlv.content);
        let name_tlv = reader.read_tlv(0)?;
        reader.finish()?;
        let name = parse_name(name_tlv, 0)?;
        return Ok(format!("dirname:{name}"));
    }
    if tlv.constructed {
        return Ok(format!("other:{}", hex(tlv.raw)));
    }
    let content = tlv.content;
    match tlv.number {
        1 => Ok(format!(
            "email:{}",
            decode_ia5_string(content, "rfc822Name")?
        )),
        2 => Ok(format!("DNS:{}", decode_ia5_string(content, "dNSName")?)),
        6 => Ok(format!(
            "URI:{}",
            decode_ia5_string(content, "uniformResourceIdentifier")?
        )),
        7 => Ok(format!("IP:{}", format_ip_address(content))),
        8 => Ok(format!("RID:{}", decode_oid_content(content)?)),
        _ => Ok(format!("other:{}", hex(tlv.raw))),
    }
}

fn decode_ia5_string(bytes: &[u8], what: &str) -> Result<String, String> {
    if !bytes.is_ascii() {
        return Err(format!("non-ASCII characters in {what}"));
    }
    std::str::from_utf8(bytes)
        .map(str::to_string)
        .map_err(|_| format!("invalid UTF-8 in {what}"))
}

fn format_ip_address(bytes: &[u8]) -> String {
    match bytes.len() {
        4 => format!("{}.{}.{}.{}", bytes[0], bytes[1], bytes[2], bytes[3]),
        16 => {
            let mut array = [0u8; 16];
            array.copy_from_slice(bytes);
            std::net::Ipv6Addr::from(array).to_string()
        }
        _ => format!("hex:{}", hex(bytes)),
    }
}

fn decode_oid_tlv(tlv: Tlv<'_>, what: &str) -> Result<String, String> {
    expect_tag(tlv, CLASS_UNIVERSAL, false, 6, what)?;
    decode_oid_content(tlv.content)
}

fn decode_oid_content(content: &[u8]) -> Result<String, String> {
    if content.is_empty() {
        return Err("empty ASN.1 OID".to_string());
    }
    if content.len() > MAX_OID_BYTES {
        return Err("ASN.1 OID is too long".to_string());
    }
    let mut arcs = Vec::new();
    let mut index = 0usize;
    while index < content.len() {
        if arcs.len() >= MAX_OID_ARCS {
            return Err("ASN.1 OID has too many arcs".to_string());
        }
        if content[index] == 0x80 {
            return Err("non-minimal ASN.1 OID arc encoding".to_string());
        }
        let mut value = 0u64;
        let mut terminated = false;
        while index < content.len() {
            let byte = content[index];
            index += 1;
            value = value
                .checked_mul(128)
                .and_then(|value| value.checked_add(u64::from(byte & 0x7f)))
                .ok_or_else(|| "ASN.1 OID arc overflow".to_string())?;
            if byte & 0x80 == 0 {
                terminated = true;
                break;
            }
        }
        if !terminated {
            return Err("truncated ASN.1 OID arc".to_string());
        }
        arcs.push(value);
    }
    let first = arcs[0];
    let (first_arc, second_arc) = if first < 40 {
        (0, first)
    } else if first < 80 {
        (1, first - 40)
    } else {
        (2, first - 80)
    };
    let mut output = format!("{first_arc}.{second_arc}");
    for arc in &arcs[1..] {
        let _ = write!(output, ".{arc}");
    }
    Ok(output)
}

fn algorithm_name(oid: &str) -> Option<&'static str> {
    match oid {
        "1.2.840.113549.1.1.1" => Some("rsaEncryption"),
        "1.2.840.113549.1.1.2" => Some("md2WithRSAEncryption"),
        "1.2.840.113549.1.1.4" => Some("md5WithRSAEncryption"),
        "1.2.840.113549.1.1.5" => Some("sha1WithRSAEncryption"),
        "1.2.840.113549.1.1.10" => Some("rsassa-pss"),
        "1.2.840.113549.1.1.11" => Some("sha256WithRSAEncryption"),
        "1.2.840.113549.1.1.12" => Some("sha384WithRSAEncryption"),
        "1.2.840.113549.1.1.13" => Some("sha512WithRSAEncryption"),
        "1.2.840.10040.4.1" => Some("dsa"),
        "1.2.840.10040.4.3" => Some("dsa-with-sha1"),
        "2.16.840.1.101.3.4.3.2" => Some("dsa-with-sha256"),
        "2.16.840.1.101.3.4.3.3" => Some("dsa-with-sha384"),
        "1.2.840.10045.2.1" => Some("ecPublicKey"),
        "1.2.840.10045.4.1" => Some("ecdsa-with-SHA1"),
        "1.2.840.10045.4.3.2" => Some("ecdsa-with-SHA256"),
        "1.2.840.10045.4.3.3" => Some("ecdsa-with-SHA384"),
        "1.2.840.10045.4.3.4" => Some("ecdsa-with-SHA512"),
        "1.2.840.10045.3.1.7" => Some("prime256v1"),
        "1.3.132.0.10" => Some("secp256k1"),
        "1.3.132.0.34" => Some("secp384r1"),
        "1.3.132.0.35" => Some("secp521r1"),
        "1.3.101.110" => Some("X25519"),
        "1.3.101.111" => Some("X448"),
        "1.3.101.112" => Some("Ed25519"),
        "1.3.101.113" => Some("Ed448"),
        _ => None,
    }
}

fn attribute_name(oid: &str) -> Option<&'static str> {
    match oid {
        "2.5.4.3" => Some("CN"),
        "2.5.4.6" => Some("C"),
        "2.5.4.7" => Some("L"),
        "2.5.4.8" => Some("ST"),
        "2.5.4.10" => Some("O"),
        "2.5.4.11" => Some("OU"),
        "2.5.4.5" => Some("serialNumber"),
        "2.5.4.4" => Some("surname"),
        "2.5.4.42" => Some("givenName"),
        "2.5.4.12" => Some("title"),
        "2.5.4.43" => Some("initials"),
        "2.5.4.46" => Some("dnQualifier"),
        "2.5.4.9" => Some("street"),
        "2.5.4.17" => Some("postalCode"),
        "2.5.4.18" => Some("postOfficeBox"),
        "2.5.4.41" => Some("name"),
        "2.5.4.15" => Some("businessCategory"),
        "2.5.4.13" => Some("description"),
        "1.2.840.113549.1.9.1" => Some("emailAddress"),
        "0.9.2342.19200300.100.1.25" => Some("DC"),
        _ => None,
    }
}

fn extension_name(oid: &str) -> Option<&'static str> {
    match oid {
        "2.5.29.9" => Some("subjectDirectoryAttributes"),
        "2.5.29.14" => Some("subjectKeyIdentifier"),
        "2.5.29.15" => Some("keyUsage"),
        "2.5.29.16" => Some("privateKeyUsagePeriod"),
        "2.5.29.17" => Some("subjectAltName"),
        "2.5.29.18" => Some("issuerAltName"),
        "2.5.29.19" => Some("basicConstraints"),
        "2.5.29.20" => Some("cRLNumber"),
        "2.5.29.30" => Some("nameConstraints"),
        "2.5.29.31" => Some("crlDistributionPoints"),
        "2.5.29.32" => Some("certificatePolicies"),
        "2.5.29.33" => Some("policyMappings"),
        "2.5.29.35" => Some("authorityKeyIdentifier"),
        "2.5.29.36" => Some("policyConstraints"),
        "2.5.29.37" => Some("extKeyUsage"),
        "2.5.29.46" => Some("freshestCRL"),
        "2.5.29.54" => Some("inhibitAnyPolicy"),
        "1.3.6.1.5.5.7.1.1" => Some("authorityInfoAccess"),
        "1.3.6.1.5.5.7.1.11" => Some("subjectInfoAccess"),
        "1.3.6.1.5.5.7.1.24" => Some("tlsFeature"),
        "1.3.6.1.4.1.11129.2.4.2" => Some("certificateTransparencySCTs"),
        _ => None,
    }
}

fn extract_pem_certificates(bytes: &[u8]) -> Result<Option<Vec<Vec<u8>>>, String> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    if !contains_subslice(bytes, BEGIN.as_bytes()) && !contains_subslice(bytes, END.as_bytes()) {
        return Ok(None);
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "invalid UTF-8 in PEM certificate data".to_string())?;
    let mut certificates = Vec::new();
    let mut current: Option<String> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if let Some(mut body) = current.take() {
            if line == END {
                certificates.push(decode_pem_body(&body)?);
            } else if line.starts_with("-----BEGIN ") {
                return Err("nested PEM block inside PEM certificate".to_string());
            } else {
                for ch in raw_line.chars() {
                    if ch.is_ascii_whitespace() {
                        continue;
                    }
                    if !ch.is_ascii() {
                        return Err("invalid character in PEM certificate".to_string());
                    }
                    body.push(ch);
                }
                current = Some(body);
            }
        } else if line == BEGIN {
            if certificates.len() >= MAX_PEM_BLOCKS {
                return Err(format!(
                    "too many PEM certificate blocks (maximum {MAX_PEM_BLOCKS})"
                ));
            }
            current = Some(String::new());
        } else if line == END {
            return Err("PEM END CERTIFICATE without matching BEGIN".to_string());
        }
    }
    if current.is_some() {
        return Err("unterminated PEM certificate block".to_string());
    }
    if certificates.is_empty() {
        Ok(None)
    } else {
        Ok(Some(certificates))
    }
}

fn decode_pem_body(body: &str) -> Result<Vec<u8>, String> {
    if body.is_empty() {
        return Err("empty PEM certificate block".to_string());
    }
    let der = BASE64
        .decode(body.as_bytes())
        .map_err(|error| format!("invalid PEM certificate base64: {error}"))?;
    if der.is_empty() {
        return Err("empty PEM certificate block".to_string());
    }
    if der.len() > MAX_CERT_BYTES {
        return Err(format!("certificate exceeds {MAX_CERT_BYTES} bytes"));
    }
    if BASE64.encode(&der) != body {
        return Err("invalid PEM certificate base64: non-canonical encoding".to_string());
    }
    Ok(der)
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

#[derive(Clone, Copy, Debug)]
struct Tlv<'a> {
    class: u8,
    constructed: bool,
    number: u32,
    content: &'a [u8],
    raw: &'a [u8],
}

struct DerReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> DerReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn is_empty(&self) -> bool {
        self.position >= self.data.len()
    }

    fn finish(&self) -> Result<(), String> {
        let trailing = self.data.len().saturating_sub(self.position);
        if trailing == 0 {
            Ok(())
        } else {
            Err(format!("unexpected trailing data: {trailing} bytes"))
        }
    }

    fn read_tlv(&mut self, depth: usize) -> Result<Tlv<'a>, String> {
        if depth > MAX_DEPTH {
            return Err(format!("ASN.1 nesting exceeds maximum depth {MAX_DEPTH}"));
        }
        let rest = &self.data[self.position..];
        if rest.is_empty() {
            return Err("unexpected end of ASN.1 data".to_string());
        }
        let first = rest[0];
        let class = first >> 6;
        let constructed = first & 0x20 != 0;
        let mut number = u32::from(first & 0x1f);
        let mut index = 1usize;
        if number == 0x1f {
            number = 0;
            let mut count = 0usize;
            loop {
                let Some(&byte) = rest.get(index) else {
                    return Err("truncated ASN.1 high tag number".to_string());
                };
                index += 1;
                if count == 0 && byte == 0x80 {
                    return Err("non-minimal ASN.1 high tag number".to_string());
                }
                count += 1;
                if count > 5 {
                    return Err("ASN.1 tag number is too large".to_string());
                }
                number = number
                    .checked_mul(128)
                    .and_then(|value| value.checked_add(u32::from(byte & 0x7f)))
                    .ok_or_else(|| "ASN.1 tag number overflow".to_string())?;
                if byte & 0x80 == 0 {
                    break;
                }
            }
            if number < 31 {
                return Err("non-minimal ASN.1 high tag form".to_string());
            }
        }
        let Some(&length_byte) = rest.get(index) else {
            return Err("truncated ASN.1 length".to_string());
        };
        index += 1;
        let length = if length_byte < 0x80 {
            usize::from(length_byte)
        } else if length_byte == 0x80 {
            return Err("indefinite ASN.1 length is not allowed".to_string());
        } else {
            let count = usize::from(length_byte & 0x7f);
            if count == 0 || count > 4 {
                return Err("ASN.1 length field is too long".to_string());
            }
            match index.checked_add(count) {
                Some(end) if end <= rest.len() => {}
                _ => return Err("truncated ASN.1 length".to_string()),
            }
            if rest[index] == 0 {
                return Err("non-minimal ASN.1 length encoding".to_string());
            }
            let mut value = 0usize;
            for _ in 0..count {
                value = (value << 8) | usize::from(rest[index]);
                index += 1;
            }
            if value < 0x80 {
                return Err("non-minimal ASN.1 long-form length".to_string());
            }
            value
        };
        let content_start = index;
        let content_end = content_start
            .checked_add(length)
            .ok_or_else(|| "ASN.1 length overflow".to_string())?;
        if content_end > rest.len() {
            return Err(format!(
                "truncated ASN.1 value: need {length} bytes, have {}",
                rest.len() - content_start
            ));
        }
        let raw = &rest[..content_end];
        let content = &rest[content_start..content_end];
        self.position += content_end;
        Ok(Tlv {
            class,
            constructed,
            number,
            content,
            raw,
        })
    }
}

fn expect_tag(
    tlv: Tlv<'_>,
    class: u8,
    constructed: bool,
    number: u32,
    what: &str,
) -> Result<(), String> {
    if tlv.class != class || tlv.constructed != constructed || tlv.number != number {
        return Err(format!(
            "invalid ASN.1 tag for {what}: expected class {class} constructed={constructed} number {number}, found class {} constructed={} number {}",
            tlv.class, tlv.constructed, tlv.number
        ));
    }
    Ok(())
}

fn sequence_reader<'a>(tlv: Tlv<'a>, what: &str) -> Result<DerReader<'a>, String> {
    expect_tag(tlv, CLASS_UNIVERSAL, true, 16, what)?;
    Ok(DerReader::new(tlv.content))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/certificate.rs"]
mod tests;
