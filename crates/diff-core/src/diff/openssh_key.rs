use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64, STANDARD_NO_PAD};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

const MAX_KEY_BLOB_BYTES: usize = 1024 * 1024;
const MAX_ENCODED_KEY_BYTES: usize = 2 * MAX_KEY_BLOB_BYTES;
const MAX_LIST_ITEMS: usize = 4096;
const ED25519_KEY_BYTES: usize = 32;
const CERT_SUFFIX: &str = "-cert-v01@openssh.com";

/// Supported OpenSSH key types that are safe to use for content detection.
/// Signature-only WebAuthn names are deliberately excluded here.
pub(crate) fn is_known_key_type(key_type: &str) -> bool {
    match key_type {
        "ssh-rsa"
        | "ssh-dss"
        | "ssh-ed25519"
        | "ecdsa-sha2-nistp256"
        | "ecdsa-sha2-nistp384"
        | "ecdsa-sha2-nistp521"
        | "sk-ssh-ed25519@openssh.com"
        | "sk-ecdsa-sha2-nistp256@openssh.com"
        | "sk-ecdsa-sha2-nistp384@openssh.com" => true,
        _ => certificate_base_type(key_type).is_some_and(is_known_key_type),
    }
}

/// Confirms that `encoded` is canonical base64 for a complete, known OpenSSH
/// public key or certificate blob. Used by content detection to avoid matching
/// arbitrary text that merely looks like an SSH key line.
pub(crate) fn is_valid_known_key_blob(encoded: &str) -> bool {
    let Ok(blob) = decode_blob(encoded) else {
        return false;
    };
    let mut reader = Reader::new(&blob);
    let Ok(key_type) = reader.string_utf8("key type") else {
        return false;
    };
    if !is_known_key_type(&key_type) {
        return false;
    }
    if let Some(base_type) = certificate_base_type(&key_type) {
        parse_certificate_fields(base_type, &mut reader).is_ok()
    } else {
        parse_key_material(&key_type, &mut reader).is_ok() && reader.finish().is_ok()
    }
}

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

    let (bits, fields, certificate) =
        if let Some(base_type) = certificate_base_type(parsed.key_type) {
            let (bits, fields, certificate) = parse_certificate_fields(base_type, &mut reader)?;
            (bits, fields, Some(certificate))
        } else {
            let (bits, fields) = parse_key_material(parsed.key_type, &mut reader)?;
            reader.finish()?;
            (bits, fields, None)
        };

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
    if let Some(certificate) = certificate {
        model.insert("certificate".to_string(), certificate);
    }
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

fn certificate_base_type(key_type: &str) -> Option<&str> {
    match key_type {
        "ssh-rsa-cert-v01@openssh.com"
        | "rsa-sha2-256-cert-v01@openssh.com"
        | "rsa-sha2-512-cert-v01@openssh.com" => Some("ssh-rsa"),
        "ssh-dss-cert-v01@openssh.com" => Some("ssh-dss"),
        "ssh-ed25519-cert-v01@openssh.com" => Some("ssh-ed25519"),
        "sk-ssh-ed25519-cert-v01@openssh.com" => Some("sk-ssh-ed25519@openssh.com"),
        "sk-ecdsa-sha2-nistp256-cert-v01@openssh.com" => Some("sk-ecdsa-sha2-nistp256@openssh.com"),
        "sk-ecdsa-sha2-nistp384-cert-v01@openssh.com" => Some("sk-ecdsa-sha2-nistp384@openssh.com"),
        kind => {
            let base = kind.strip_suffix(CERT_SUFFIX)?;
            if base
                .strip_prefix("ecdsa-sha2-")
                .is_some_and(|curve| matches!(curve, "nistp256" | "nistp384" | "nistp521"))
                || matches!(
                    base,
                    "sk-ssh-ed25519@openssh.com"
                        | "sk-ecdsa-sha2-nistp256@openssh.com"
                        | "sk-ecdsa-sha2-nistp384@openssh.com"
                )
            {
                Some(base)
            } else {
                None
            }
        }
    }
}

fn parse_key_material(
    key_type: &str,
    reader: &mut Reader<'_>,
) -> Result<(usize, Map<String, Value>), String> {
    let mut fields = Map::new();
    let bits;
    match key_type {
        "ssh-rsa" => {
            let e = reader.positive_mpint("RSA exponent")?;
            let n = reader.positive_mpint("RSA modulus")?;
            bits = mpint_bits(&n);
            fields.insert("e".to_string(), Value::String(hex(&e)));
            fields.insert("n".to_string(), Value::String(hex(&n)));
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
        }
        "ssh-ed25519" => {
            let key = reader.string()?;
            validate_ed25519_key(&key)?;
            bits = key.len() * 8;
            fields.insert("key".to_string(), Value::String(hex(&key)));
        }
        kind if kind.starts_with("ecdsa-sha2-") => {
            let expected_curve = &kind["ecdsa-sha2-".len()..];
            if expected_curve.is_empty() {
                return Err("OpenSSH ECDSA key type is missing a curve name".to_string());
            }
            if ecdsa_curve_params(expected_curve).is_none() {
                return Err(format!(
                    "unsupported OpenSSH ECDSA curve in key type: {expected_curve}"
                ));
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
        }
        "sk-ssh-ed25519@openssh.com" => {
            let key = reader.string()?;
            validate_ed25519_key(&key)?;
            let application = reader.string_utf8("security key application")?;
            bits = key.len() * 8;
            fields.insert("key".to_string(), Value::String(hex(&key)));
            fields.insert("application".to_string(), Value::String(application));
        }
        kind if kind.starts_with("sk-ecdsa-sha2-") => {
            let expected_curve = kind
                .strip_prefix("sk-ecdsa-sha2-")
                .and_then(|rest| rest.strip_suffix("@openssh.com"))
                .ok_or_else(|| "invalid OpenSSH security key ECDSA type".to_string())?;
            if !matches!(expected_curve, "nistp256" | "nistp384") {
                return Err(format!(
                    "unsupported OpenSSH security key ECDSA curve: {expected_curve}"
                ));
            }
            let curve = reader.string_utf8("ECDSA curve")?;
            if curve != expected_curve {
                return Err(format!(
                    "OpenSSH security key curve mismatch: {expected_curve} expected, got {curve}"
                ));
            }
            let point = reader.string()?;
            bits = ecdsa_point_bits(&curve, &point)?;
            let application = reader.string_utf8("security key application")?;
            fields.insert("curve".to_string(), Value::String(curve));
            fields.insert("point".to_string(), Value::String(hex(&point)));
            fields.insert("application".to_string(), Value::String(application));
        }
        _ => {
            bits = 0;
            let remaining = hex(reader.remaining());
            fields.insert("remaining".to_string(), Value::String(remaining));
            reader.position = reader.data.len();
        }
    }
    Ok((bits, fields))
}

fn parse_certificate_fields(
    base_type: &str,
    reader: &mut Reader<'_>,
) -> Result<(usize, Map<String, Value>, Value), String> {
    let nonce = reader.string()?;
    let (bits, fields) = parse_key_material(base_type, reader)?;

    let serial = reader.u64()?;
    let cert_type_raw = reader.u32()?;
    let cert_type = match cert_type_raw {
        1 => Value::String("user".to_string()),
        2 => Value::String("host".to_string()),
        other => Value::Number(u64::from(other).into()),
    };
    let key_id = reader.string_utf8("certificate key ID")?;

    let principals_raw = reader.string()?;
    let valid_principals = parse_string_sequence(&principals_raw, "valid principal")?;
    let valid_after = reader.u64()?;
    let valid_before = reader.u64()?;

    let critical_options_raw = reader.string()?;
    let critical_options = parse_certificate_options(&critical_options_raw, "critical option")?;
    let extensions_raw = reader.string()?;
    let extensions = parse_certificate_options(&extensions_raw, "extension")?;

    let reserved = reader.string()?;
    let signature_key_blob = reader.string()?;
    let signature_blob = reader.string()?;
    reader.finish()?;

    let signature_key = parse_nested_public_key(&signature_key_blob)?;
    let signature = parse_signature_blob(&signature_blob)?;

    let mut certificate = Map::new();
    certificate.insert("nonce".to_string(), Value::String(hex(&nonce)));
    certificate.insert("serial".to_string(), Value::Number(serial.into()));
    certificate.insert("cert_type".to_string(), cert_type);
    certificate.insert("key_id".to_string(), Value::String(key_id));
    certificate.insert(
        "valid_principals".to_string(),
        Value::Array(valid_principals.into_iter().map(Value::String).collect()),
    );
    certificate.insert("valid_after".to_string(), Value::Number(valid_after.into()));
    certificate.insert(
        "valid_before".to_string(),
        Value::Number(valid_before.into()),
    );
    certificate.insert("critical_options".to_string(), critical_options);
    certificate.insert("extensions".to_string(), extensions);
    certificate.insert("reserved".to_string(), Value::String(hex(&reserved)));
    certificate.insert("signature_key".to_string(), signature_key);
    certificate.insert("signature".to_string(), signature);
    Ok((bits, fields, Value::Object(certificate)))
}

fn parse_string_sequence(data: &[u8], what: &str) -> Result<Vec<String>, String> {
    let mut reader = Reader::new(data);
    let mut values = Vec::new();
    while !reader.is_empty() {
        if values.len() >= MAX_LIST_ITEMS {
            return Err(format!("too many OpenSSH certificate {what} entries"));
        }
        values.push(reader.string_utf8(what)?);
    }
    Ok(values)
}

fn parse_certificate_options(data: &[u8], what: &str) -> Result<Value, String> {
    let mut reader = Reader::new(data);
    let mut options = Map::new();
    let mut previous: Option<String> = None;
    while !reader.is_empty() {
        if options.len() >= MAX_LIST_ITEMS {
            return Err(format!("too many OpenSSH certificate {what} entries"));
        }
        let name = reader.string_utf8(what)?;
        if name.is_empty() {
            return Err(format!("empty OpenSSH certificate {what} name"));
        }
        if let Some(previous) = previous.as_deref() {
            if name == previous {
                return Err(format!("duplicate OpenSSH certificate {what}: {name}"));
            }
            if name.as_str() < previous {
                return Err(format!(
                    "OpenSSH certificate {what} entries are not lexically ordered: {name} after {previous}"
                ));
            }
        }
        let value = reader.string()?;
        validate_certificate_option_value(what, &name, &value)?;
        options.insert(name.clone(), Value::String(hex(&value)));
        previous = Some(name);
    }
    Ok(Value::Object(options))
}

fn validate_certificate_option_value(what: &str, name: &str, value: &[u8]) -> Result<(), String> {
    let empty_only = match what {
        "critical option" => matches!(name, "verify-required"),
        "extension" => matches!(
            name,
            "no-touch-required"
                | "permit-X11-forwarding"
                | "permit-agent-forwarding"
                | "permit-port-forwarding"
                | "permit-pty"
                | "permit-user-rc"
        ),
        _ => false,
    };
    if empty_only && !value.is_empty() {
        return Err(format!(
            "OpenSSH certificate {what} {name} must have an empty value"
        ));
    }
    if what == "critical option" && matches!(name, "force-command" | "source-address") {
        std::str::from_utf8(value)
            .map_err(|_| format!("invalid UTF-8 in OpenSSH certificate {what} value: {name}"))?;
        if value.contains(&0) {
            return Err(format!(
                "NUL byte in OpenSSH certificate {what} value: {name}"
            ));
        }
    }
    Ok(())
}

fn parse_nested_public_key(blob: &[u8]) -> Result<Value, String> {
    let mut reader = Reader::new(blob);
    let key_type = reader.string_utf8("signature key type")?;
    if certificate_base_type(&key_type).is_some() {
        return Err("nested OpenSSH certificate signature keys are not supported".to_string());
    }
    let (bits, fields) = parse_key_material(&key_type, &mut reader)?;
    reader.finish()?;
    let mut model = Map::new();
    model.insert("key_type".to_string(), Value::String(key_type));
    model.insert("bits".to_string(), Value::Number((bits as u64).into()));
    model.insert("fields".to_string(), Value::Object(fields));
    model.insert(
        "fingerprint".to_string(),
        Value::String(format!(
            "SHA256:{}",
            STANDARD_NO_PAD.encode(Sha256::digest(blob))
        )),
    );
    Ok(Value::Object(model))
}

fn parse_signature_blob(blob: &[u8]) -> Result<Value, String> {
    let mut reader = Reader::new(blob);
    let algorithm = reader.string_utf8("signature algorithm")?;
    let signature = reader.string()?;
    let mut object = Map::new();
    object.insert("algorithm".to_string(), Value::String(algorithm.clone()));
    object.insert("blob_hex".to_string(), Value::String(hex(&signature)));
    if is_ecdsa_signature_algorithm(&algorithm) {
        let (r, s) = parse_ecdsa_signature(&signature)?;
        object.insert("r".to_string(), Value::String(hex(&r)));
        object.insert("s".to_string(), Value::String(hex(&s)));
    }
    if is_sk_signature_algorithm(&algorithm) {
        if algorithm == "sk-ssh-ed25519@openssh.com" && signature.len() != 64 {
            return Err(format!(
                "invalid OpenSSH security key Ed25519 signature length: expected 64 bytes, got {}",
                signature.len()
            ));
        }
        let flags = reader.u8()?;
        let counter = reader.u32()?;
        object.insert("flags".to_string(), Value::Number(u64::from(flags).into()));
        object.insert(
            "counter".to_string(),
            Value::Number(u64::from(counter).into()),
        );
        object.insert("user_presence".to_string(), Value::Bool(flags & 0x01 != 0));
        object.insert(
            "user_verification".to_string(),
            Value::Bool(flags & 0x04 != 0),
        );
        if is_webauthn_signature_algorithm(&algorithm) {
            let origin = reader.string_utf8("webauthn origin")?;
            let client_data = reader.string_utf8("webauthn client data")?;
            let extensions = reader.string()?;
            object.insert("origin".to_string(), Value::String(origin));
            object.insert("client_data".to_string(), Value::String(client_data));
            object.insert("extensions".to_string(), Value::String(hex(&extensions)));
        }
    }
    reader.finish()?;
    Ok(Value::Object(object))
}

fn is_webauthn_signature_algorithm(algorithm: &str) -> bool {
    matches!(
        algorithm,
        "webauthn-sk-ecdsa-sha2-nistp256@openssh.com"
            | "webauthn-sk-ecdsa-sha2-nistp256-cert-v01@openssh.com"
            | "webauthn-sk-ecdsa-sha2-nistp384@openssh.com"
            | "webauthn-sk-ecdsa-sha2-nistp384-cert-v01@openssh.com"
    )
}

fn is_sk_ecdsa_signature_algorithm(algorithm: &str) -> bool {
    matches!(
        algorithm,
        "sk-ecdsa-sha2-nistp256@openssh.com"
            | "sk-ecdsa-sha2-nistp256-cert-v01@openssh.com"
            | "sk-ecdsa-sha2-nistp384@openssh.com"
            | "sk-ecdsa-sha2-nistp384-cert-v01@openssh.com"
    ) || is_webauthn_signature_algorithm(algorithm)
}

fn is_sk_signature_algorithm(algorithm: &str) -> bool {
    is_sk_ecdsa_signature_algorithm(algorithm)
        || matches!(
            algorithm,
            "sk-ssh-ed25519@openssh.com" | "sk-ssh-ed25519-cert-v01@openssh.com"
        )
}

fn is_ecdsa_signature_algorithm(algorithm: &str) -> bool {
    algorithm.starts_with("ecdsa-sha2-") || is_sk_ecdsa_signature_algorithm(algorithm)
}

fn parse_ecdsa_signature(data: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut reader = Reader::new(data);
    let r = reader.positive_mpint("ECDSA signature r")?;
    let s = reader.positive_mpint("ECDSA signature s")?;
    reader.finish()?;
    Ok((r, s))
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

fn ecdsa_curve_params(curve: &str) -> Option<(usize, usize)> {
    match curve {
        "nistp256" => Some((256, 32)),
        "nistp384" => Some((384, 48)),
        "nistp521" => Some((521, 66)),
        _ => None,
    }
}

fn ecdsa_point_bits(curve: &str, point: &[u8]) -> Result<usize, String> {
    let Some((bits, coordinate_bytes)) = ecdsa_curve_params(curve) else {
        return Err(format!("unsupported OpenSSH ECDSA curve: {curve}"));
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
    if point[1..].iter().all(|byte| *byte == 0) {
        return Err(format!(
            "invalid OpenSSH ECDSA point for {curve}: coordinates are all zero"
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

    fn is_empty(&self) -> bool {
        self.position >= self.data.len()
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

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.bytes(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.bytes(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, String> {
        let bytes = self.bytes(8)?;
        Ok(u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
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
