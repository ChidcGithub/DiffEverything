use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64, STANDARD_NO_PAD};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

const MAX_KEY_BLOB_BYTES: usize = 1024 * 1024;
const MAX_ENCODED_KEY_BYTES: usize = 2 * MAX_KEY_BLOB_BYTES;
const ED25519_KEY_BYTES: usize = 32;

/// Parse an OpenSSH public key line into a semantic key model.
///
/// The base64 wire blob is decoded so RSA/DSA/ECDSA/Ed25519 fields can be
/// compared individually instead of as opaque base64 text. Authorized-key line
/// options are accepted and exposed alongside the parsed key parameters.
pub fn parse_public_key(bytes: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let parsed = parse_key_line(text)?;
    let blob = decode_blob(parsed.encoded)?;

    let mut reader = Reader::new(&blob);
    let inner_type = reader.string_utf8("key type")?;
    if inner_type != parsed.key_type {
        return Err(format!(
            "OpenSSH key type mismatch: {} != {inner_type}",
            parsed.key_type
        ));
    }

    let mut fields = Map::new();
    let bits;
    match parsed.key_type {
        "ssh-rsa" => {
            let e = reader.positive_mpint("RSA exponent")?;
            let n = reader.positive_mpint("RSA modulus")?;
            bits = mpint_bits(&n);
            fields.insert("e".to_string(), Value::String(hex(&e)));
            fields.insert("n".to_string(), Value::String(hex(&n)));
            reader.finish()?;
        }
        "ssh-dss" => {
            let p = reader.positive_mpint("DSA p")?;
            let q = reader.positive_mpint("DSA q")?;
            let g = reader.positive_mpint("DSA g")?;
            let y = reader.positive_mpint("DSA y")?;
            bits = mpint_bits(&p);
            fields.insert("p".to_string(), Value::String(hex(&p)));
            fields.insert("q".to_string(), Value::String(hex(&q)));
            fields.insert("g".to_string(), Value::String(hex(&g)));
            fields.insert("y".to_string(), Value::String(hex(&y)));
            reader.finish()?;
        }
        "ssh-ed25519" => {
            let key = reader.string()?;
            validate_ed25519_key(&key)?;
            bits = key.len() * 8;
            fields.insert("key".to_string(), Value::String(hex(&key)));
            reader.finish()?;
        }
        kind if kind.starts_with("ecdsa-sha2-") => {
            let expected_curve = &kind["ecdsa-sha2-".len()..];
            if expected_curve.is_empty() {
                return Err("OpenSSH ECDSA key type is missing a curve name".to_string());
            }
            let curve = reader.string_utf8("ECDSA curve")?;
            if curve != expected_curve {
                return Err(format!(
                    "OpenSSH ECDSA curve mismatch: {kind} declares {curve}"
                ));
            }
            let point = reader.string()?;
            bits = ecdsa_point_bits(&curve, &point)?;
            fields.insert("curve".to_string(), Value::String(curve));
            fields.insert("point".to_string(), Value::String(hex(&point)));
            reader.finish()?;
        }
        "sk-ssh-ed25519@openssh.com" => {
            let key = reader.string()?;
            validate_ed25519_key(&key)?;
            let application = reader.string_utf8("security key application")?;
            bits = key.len() * 8;
            fields.insert("key".to_string(), Value::String(hex(&key)));
            fields.insert("application".to_string(), Value::String(application));
            reader.finish()?;
        }
        "sk-ecdsa-sha2-nistp256@openssh.com" => {
            let curve = reader.string_utf8("ECDSA curve")?;
            if curve != "nistp256" {
                return Err(format!(
                    "OpenSSH security key curve mismatch: nistp256 expected, got {curve}"
                ));
            }
            let point = reader.string()?;
            bits = ecdsa_point_bits(&curve, &point)?;
            let application = reader.string_utf8("security key application")?;
            fields.insert("curve".to_string(), Value::String(curve));
            fields.insert("point".to_string(), Value::String(hex(&point)));
            fields.insert("application".to_string(), Value::String(application));
            reader.finish()?;
        }
        _ => {
            bits = 0;
            fields.insert(
                "remaining".to_string(),
                Value::String(hex(reader.remaining())),
            );
        }
    }

    let mut model = Map::new();
    model.insert(
        "format".to_string(),
        Value::String("openssh-key".to_string()),
    );
    model.insert(
        "key_type".to_string(),
        Value::String(parsed.key_type.to_string()),
    );
    model.insert("bits".to_string(), Value::Number((bits as u64).into()));
    model.insert(
        "comment".to_string(),
        Value::String(parsed.comment.to_string()),
    );
    if let Some(options) = parsed.options {
        model.insert("options".to_string(), Value::String(options.to_string()));
    }
    model.insert("fields".to_string(), Value::Object(fields));
    model.insert(
        "fingerprint".to_string(),
        Value::String(format!(
            "SHA256:{}",
            STANDARD_NO_PAD.encode(Sha256::digest(&blob))
        )),
    );
    model.insert(
        "blob_digest".to_string(),
        Value::String(format!("{:016x}", fnv1a64(&blob))),
    );
    Ok(Value::Object(model))
}

struct ParsedLine<'a> {
    options: Option<&'a str>,
    key_type: &'a str,
    encoded: &'a str,
    comment: &'a str,
}

fn parse_key_line(text: &str) -> Result<ParsedLine<'_>, String> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .ok_or_else(|| "empty OpenSSH public key".to_string())?;
    let Some((first, after_first)) = next_field(line, 0) else {
        return Err("empty OpenSSH public key".to_string());
    };
    let Some((second, after_second)) = next_field(line, after_first) else {
        return Err("missing OpenSSH key blob".to_string());
    };
    if looks_like_key_type(second) {
        let Some((third, after_third)) = next_field(line, after_second) else {
            return Err("missing OpenSSH key blob".to_string());
        };
        return Ok(ParsedLine {
            options: Some(first),
            key_type: second,
            encoded: third,
            comment: line[after_third..].trim(),
        });
    }
    Ok(ParsedLine {
        options: None,
        key_type: first,
        encoded: second,
        comment: line[after_second..].trim(),
    })
}

fn next_field(line: &str, mut position: usize) -> Option<(&str, usize)> {
    while position < line.len() {
        let ch = line[position..].chars().next()?;
        if !ch.is_whitespace() {
            break;
        }
        position += ch.len_utf8();
    }
    if position >= line.len() {
        return None;
    }
    let start = position;
    let mut in_quotes = false;
    let mut escaped = false;
    for (offset, ch) in line[start..].char_indices() {
        let index = start + offset;
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if ch.is_whitespace() && !in_quotes {
            return Some((&line[start..index], index));
        }
    }
    Some((&line[start..], line.len()))
}

fn looks_like_key_type(token: &str) -> bool {
    token.contains('-')
        && token
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '@' | '.'))
}

fn decode_blob(encoded: &str) -> Result<Vec<u8>, String> {
    if encoded.len() > MAX_ENCODED_KEY_BYTES {
        return Err(format!(
            "OpenSSH key blob exceeds {MAX_KEY_BLOB_BYTES} bytes"
        ));
    }
    let blob = BASE64
        .decode(encoded)
        .map_err(|error| format!("invalid OpenSSH base64: {error}"))?;
    if blob.is_empty() {
        return Err("empty OpenSSH key blob".to_string());
    }
    if blob.len() > MAX_KEY_BLOB_BYTES {
        return Err(format!(
            "OpenSSH key blob exceeds {MAX_KEY_BLOB_BYTES} bytes"
        ));
    }
    if BASE64.encode(&blob) != encoded {
        return Err("invalid OpenSSH base64: non-canonical encoding".to_string());
    }
    Ok(blob)
}

fn validate_ed25519_key(key: &[u8]) -> Result<(), String> {
    if key.len() != ED25519_KEY_BYTES {
        return Err(format!(
            "invalid OpenSSH Ed25519 key length: expected {ED25519_KEY_BYTES} bytes, got {}",
            key.len()
        ));
    }
    Ok(())
}

fn ecdsa_point_bits(curve: &str, point: &[u8]) -> Result<usize, String> {
    let Some((bits, coordinate_bytes)) = (match curve {
        "nistp256" => Some((256usize, 32usize)),
        "nistp384" => Some((384, 48)),
        "nistp521" => Some((521, 66)),
        _ => None,
    }) else {
        return Ok(0);
    };
    let expected_len = 1 + 2 * coordinate_bytes;
    if point.len() != expected_len {
        return Err(format!(
            "invalid OpenSSH ECDSA point length for {curve}: expected {expected_len} bytes, got {}",
            point.len()
        ));
    }
    if point.first() != Some(&0x04) {
        return Err(format!(
            "invalid OpenSSH ECDSA point encoding for {curve}: expected uncompressed point"
        ));
    }
    Ok(bits)
}

fn mpint_bits(value: &[u8]) -> usize {
    let Some(first) = value.iter().position(|byte| *byte != 0) else {
        return 0;
    };
    let top_bits = 8 - value[first].leading_zeros() as usize;
    (value.len() - first - 1) * 8 + top_bits
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in data {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

struct Reader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn remaining(&self) -> &'a [u8] {
        &self.data[self.position.min(self.data.len())..]
    }

    fn finish(&self) -> Result<(), String> {
        let trailing = self.remaining().len();
        if trailing == 0 {
            Ok(())
        } else {
            Err(format!(
                "OpenSSH key has {trailing} unexpected trailing bytes"
            ))
        }
    }

    fn bytes(&mut self, count: usize) -> Result<&'a [u8], String> {
        let end = self
            .position
            .checked_add(count)
            .ok_or_else(|| "OpenSSH key size overflow".to_string())?;
        let slice = self
            .data
            .get(self.position..end)
            .ok_or_else(|| "truncated OpenSSH key".to_string())?;
        self.position = end;
        Ok(slice)
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.bytes(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn string(&mut self) -> Result<Vec<u8>, String> {
        let length = self.u32()? as usize;
        Ok(self.bytes(length)?.to_vec())
    }

    fn string_utf8(&mut self, field: &str) -> Result<String, String> {
        let bytes = self.string()?;
        String::from_utf8(bytes).map_err(|_| format!("invalid UTF-8 in OpenSSH {field}"))
    }

    fn positive_mpint(&mut self, field: &str) -> Result<Vec<u8>, String> {
        let raw = self.string()?;
        if raw.first().is_some_and(|byte| byte & 0x80 != 0) {
            return Err(format!("OpenSSH {field} is negative"));
        }
        let Some(start) = raw.iter().position(|byte| *byte != 0) else {
            return Err(format!("OpenSSH {field} is zero"));
        };
        Ok(raw[start..].to_vec())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/openssh_key.rs"]
mod tests;
