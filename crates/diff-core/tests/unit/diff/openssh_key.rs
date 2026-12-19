//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

fn ssh_string(bytes: &[u8]) -> Vec<u8> {
    let mut out = (bytes.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(bytes);
    out
}

fn ssh_mpint_raw(bytes: &[u8]) -> Vec<u8> {
    ssh_string(bytes)
}

fn ssh_mpint_positive(magnitude: &[u8]) -> Vec<u8> {
    let trimmed = match magnitude.iter().position(|byte| *byte != 0) {
        Some(start) => &magnitude[start..],
        None => &[],
    };
    let mut bytes = Vec::with_capacity(trimmed.len() + 1);
    if trimmed.first().is_some_and(|byte| byte & 0x80 != 0) {
        bytes.push(0);
    }
    bytes.extend_from_slice(trimmed);
    ssh_string(&bytes)
}

fn key_blob(key_type: &str, fields: &[Vec<u8>]) -> Vec<u8> {
    let mut blob = ssh_string(key_type.as_bytes());
    for field in fields {
        blob.extend_from_slice(field);
    }
    blob
}

fn key_line(key_type: &str, blob: &[u8], comment: &str) -> String {
    let encoded = BASE64.encode(blob);
    if comment.is_empty() {
        format!("{key_type} {encoded}\n")
    } else {
        format!("{key_type} {encoded} {comment}\n")
    }
}

fn ed25519_blob(key: &[u8]) -> Vec<u8> {
    key_blob("ssh-ed25519", &[ssh_string(key)])
}

fn ecdsa_blob(key_type: &str, curve: &str, point: &[u8]) -> Vec<u8> {
    key_blob(key_type, &[ssh_string(curve.as_bytes()), ssh_string(point)])
}

fn uncompressed_point(coordinate_bytes: usize) -> Vec<u8> {
    let mut point = Vec::with_capacity(1 + 2 * coordinate_bytes);
    point.push(0x04);
    point.extend(std::iter::repeat_n(0x11, coordinate_bytes));
    point.extend(std::iter::repeat_n(0x22, coordinate_bytes));
    point
}

fn rsa_blob_from_mpints(e: &[u8], n: &[u8]) -> Vec<u8> {
    key_blob("ssh-rsa", &[ssh_mpint_raw(e), ssh_mpint_raw(n)])
}

#[test]
fn parses_dsa_and_rsa_keys() {
    let dsa = std::fs::read(fixture("ssh/test_openssh_pub_key1.pub")).unwrap();
    let dsa = parse_public_key(&dsa).unwrap();
    assert_eq!(dsa["key_type"], "ssh-dss");
    assert_eq!(dsa["comment"], "Test1");
    assert_eq!(dsa["bits"], 1024);
    let p = dsa["fields"]["p"].as_str().unwrap();
    assert!(p.len() > 10);
    assert!(!p.starts_with("00"));
    assert!(dsa.get("options").is_none());

    let rsa = std::fs::read(fixture("ssh/test_openssh_pub_key2.pub")).unwrap();
    let rsa = parse_public_key(&rsa).unwrap();
    assert_eq!(rsa["key_type"], "ssh-rsa");
    assert_eq!(rsa["comment"], "Test2");
    assert!(rsa["bits"].as_u64().unwrap() >= 2048);
    assert_eq!(rsa["fields"]["e"], "010001");
    let n = rsa["fields"]["n"].as_str().unwrap();
    assert!(!n.starts_with("00"));
    assert!(n.len() > 512);
    let fingerprint = rsa["fingerprint"].as_str().unwrap();
    assert!(fingerprint.starts_with("SHA256:"));
    assert!(!fingerprint.ends_with('='));
}

#[test]
fn parses_whitespace_comments_and_authorized_key_options() {
    let key = [0x5a; ED25519_KEY_BYTES];
    let encoded = BASE64.encode(ed25519_blob(&key));
    let text = format!("\r\n \t\n  ssh-ed25519 \t  {encoded}   user@host  with  spaces  \r\n");
    let parsed = parse_public_key(text.as_bytes()).unwrap();
    assert_eq!(parsed["key_type"], "ssh-ed25519");
    assert_eq!(parsed["comment"], "user@host  with  spaces");
    assert_eq!(parsed["bits"], 256);
    assert_eq!(parsed["fields"]["key"], hex(&key));
    assert!(parsed.get("options").is_none());

    let options = r#"no-pty,command="echo hello world""#;
    let line = format!("  {options}  ssh-ed25519\t{encoded}  laptop  key  ");
    let parsed = parse_public_key(line.as_bytes()).unwrap();
    assert_eq!(parsed["options"], options);
    assert_eq!(parsed["key_type"], "ssh-ed25519");
    assert_eq!(parsed["comment"], "laptop  key");
    assert_eq!(parsed["fields"]["key"], hex(&key));

    let restricted = format!("restrict ssh-ed25519 {encoded}");
    let parsed = parse_public_key(restricted.as_bytes()).unwrap();
    assert_eq!(parsed["options"], "restrict");
    assert_eq!(parsed["comment"], "");
}

#[test]
fn rejects_invalid_noncanonical_and_oversized_base64() {
    assert!(parse_public_key(b"ssh-rsa !!! comment").is_err());

    let url_safe_blob = ed25519_blob(&[0xff; ED25519_KEY_BYTES]);
    let canonical = BASE64.encode(&url_safe_blob);
    assert!(canonical.contains('/'));
    let url_safe = canonical.replace('/', "_");
    let error = parse_public_key(format!("ssh-ed25519 {url_safe} comment").as_bytes()).unwrap_err();
    assert!(error.contains("base64"), "{error}");

    let short_blob = key_blob("x-key", &[vec![0u8]]);
    let canonical_short = BASE64.encode(&short_blob);
    assert!(canonical_short.ends_with("AA=="));
    let unpadded = canonical_short.trim_end_matches('=');
    assert!(parse_public_key(format!("x-key {unpadded} comment").as_bytes()).is_err());
    let noncanonical = format!("{}B==", &canonical_short[..canonical_short.len() - 3]);
    let error = parse_public_key(format!("x-key {noncanonical} comment").as_bytes()).unwrap_err();
    assert!(error.contains("base64"), "{error}");

    let oversized = "A".repeat(MAX_ENCODED_KEY_BYTES + 4);
    let error =
        parse_public_key(format!("ssh-ed25519 {oversized} comment").as_bytes()).unwrap_err();
    assert!(error.contains("exceeds"), "{error}");
}

#[test]
fn normalizes_mpint_fields_and_computes_exact_bits() {
    let canonical = key_blob(
        "ssh-rsa",
        &[
            ssh_mpint_positive(&[0x01, 0x00, 0x01]),
            ssh_mpint_positive(&[0xc3, 0x01, 0xff]),
        ],
    );
    let redundant = rsa_blob_from_mpints(
        &[0x00, 0x00, 0x01, 0x00, 0x01],
        &[0x00, 0x00, 0x00, 0xc3, 0x01, 0xff],
    );
    let canonical = parse_public_key(key_line("ssh-rsa", &canonical, "a").as_bytes()).unwrap();
    let redundant = parse_public_key(key_line("ssh-rsa", &redundant, "b").as_bytes()).unwrap();
    assert_eq!(canonical["fields"]["e"], "010001");
    assert_eq!(canonical["fields"]["n"], "c301ff");
    assert_eq!(redundant["fields"], canonical["fields"]);
    assert_eq!(canonical["bits"], 24);
    assert_eq!(redundant["bits"], 24);

    let low_top_bit = rsa_blob_from_mpints(&[0x03], &[0x7f, 0xff]);
    let parsed = parse_public_key(key_line("ssh-rsa", &low_top_bit, "").as_bytes()).unwrap();
    assert_eq!(parsed["bits"], 15);
    assert_eq!(parsed["fields"]["n"], "7fff");

    let high_top_bit = rsa_blob_from_mpints(&[0x03], &[0x00, 0x80, 0x00]);
    let parsed = parse_public_key(key_line("ssh-rsa", &high_top_bit, "").as_bytes()).unwrap();
    assert_eq!(parsed["bits"], 16);
    assert_eq!(parsed["fields"]["n"], "8000");

    let negative = rsa_blob_from_mpints(&[0x80, 0x01], &[0x00, 0x80, 0x00]);
    let error = parse_public_key(key_line("ssh-rsa", &negative, "").as_bytes()).unwrap_err();
    assert!(error.contains("negative"), "{error}");

    let zero = rsa_blob_from_mpints(&[], &[0x00, 0x80, 0x00]);
    let error = parse_public_key(key_line("ssh-rsa", &zero, "").as_bytes()).unwrap_err();
    assert!(error.contains("zero"), "{error}");
}

#[test]
fn computes_standard_fingerprint_independent_of_comment() {
    let key = [0x11; ED25519_KEY_BYTES];
    let blob = ed25519_blob(&key);
    let encoded = BASE64.encode(&blob);
    let first =
        parse_public_key(format!("ssh-ed25519 {encoded} first comment").as_bytes()).unwrap();
    let second =
        parse_public_key(format!("ssh-ed25519 {encoded} second comment").as_bytes()).unwrap();
    let expected = format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(&blob)));
    assert_eq!(first["fingerprint"], expected);
    assert_eq!(first["fingerprint"], second["fingerprint"]);
    assert_eq!(first["blob_digest"], second["blob_digest"]);
    assert_ne!(first["comment"], second["comment"]);

    let changed = ed25519_blob(&[0x12; ED25519_KEY_BYTES]);
    let third =
        parse_public_key(key_line("ssh-ed25519", &changed, "first comment").as_bytes()).unwrap();
    assert_ne!(first["fingerprint"], third["fingerprint"]);
}

#[test]
fn rejects_truncated_trailing_and_mismatched_blobs() {
    let blob = ed25519_blob(&[0x33; ED25519_KEY_BYTES]);
    let mut truncated = blob.clone();
    truncated.pop();
    let error = parse_public_key(key_line("ssh-ed25519", &truncated, "").as_bytes()).unwrap_err();
    assert!(error.contains("truncated"), "{error}");

    let mut trailing = blob.clone();
    trailing.push(0);
    let error = parse_public_key(key_line("ssh-ed25519", &trailing, "").as_bytes()).unwrap_err();
    assert!(error.contains("trailing"), "{error}");

    let error = parse_public_key(key_line("ssh-rsa", &blob, "").as_bytes()).unwrap_err();
    assert!(error.contains("mismatch"), "{error}");

    let mut huge_length = ssh_string(b"ssh-ed25519");
    huge_length.extend_from_slice(&u32::MAX.to_be_bytes());
    let error = parse_public_key(key_line("ssh-ed25519", &huge_length, "").as_bytes()).unwrap_err();
    assert!(error.contains("truncated"), "{error}");

    let invalid_type = ssh_string(&[0xff, 0xfe]);
    let error = parse_public_key(key_line("ssh-future", &invalid_type, "").as_bytes()).unwrap_err();
    assert!(error.contains("UTF-8"), "{error}");
}

#[test]
fn validates_ecdsa_ed25519_and_security_keys() {
    let point = uncompressed_point(32);
    let blob = ecdsa_blob("ecdsa-sha2-nistp256", "nistp256", &point);
    let parsed =
        parse_public_key(key_line("ecdsa-sha2-nistp256", &blob, "ecdsa").as_bytes()).unwrap();
    assert_eq!(parsed["bits"], 256);
    assert_eq!(parsed["fields"]["curve"], "nistp256");
    assert_eq!(parsed["fields"]["point"], hex(&point));

    let p384_blob = ecdsa_blob("ecdsa-sha2-nistp384", "nistp384", &uncompressed_point(48));
    let parsed =
        parse_public_key(key_line("ecdsa-sha2-nistp384", &p384_blob, "").as_bytes()).unwrap();
    assert_eq!(parsed["bits"], 384);

    let p521_blob = ecdsa_blob("ecdsa-sha2-nistp521", "nistp521", &uncompressed_point(66));
    let parsed =
        parse_public_key(key_line("ecdsa-sha2-nistp521", &p521_blob, "").as_bytes()).unwrap();
    assert_eq!(parsed["bits"], 521);

    let mismatched = ecdsa_blob("ecdsa-sha2-nistp256", "nistp384", &uncompressed_point(48));
    let error =
        parse_public_key(key_line("ecdsa-sha2-nistp256", &mismatched, "").as_bytes()).unwrap_err();
    assert!(error.contains("curve"), "{error}");

    let mut compressed = point.clone();
    compressed[0] = 0x02;
    let compressed_blob = ecdsa_blob("ecdsa-sha2-nistp256", "nistp256", &compressed);
    let error = parse_public_key(key_line("ecdsa-sha2-nistp256", &compressed_blob, "").as_bytes())
        .unwrap_err();
    assert!(error.contains("point"), "{error}");

    let short_blob = ecdsa_blob("ecdsa-sha2-nistp256", "nistp256", &point[..point.len() - 1]);
    let error =
        parse_public_key(key_line("ecdsa-sha2-nistp256", &short_blob, "").as_bytes()).unwrap_err();
    assert!(error.contains("point"), "{error}");

    let short_ed25519 = ed25519_blob(&[0x44; ED25519_KEY_BYTES - 1]);
    let error =
        parse_public_key(key_line("ssh-ed25519", &short_ed25519, "").as_bytes()).unwrap_err();
    assert!(error.contains("Ed25519"), "{error}");

    let sk_ed = key_blob(
        "sk-ssh-ed25519@openssh.com",
        &[
            ssh_string(&[0x55; ED25519_KEY_BYTES]),
            ssh_string(b"ssh:example"),
        ],
    );
    let parsed =
        parse_public_key(key_line("sk-ssh-ed25519@openssh.com", &sk_ed, "").as_bytes()).unwrap();
    assert_eq!(parsed["bits"], 256);
    assert_eq!(parsed["fields"]["application"], "ssh:example");

    let bad_sk_ed = key_blob(
        "sk-ssh-ed25519@openssh.com",
        &[
            ssh_string(&[0x55; ED25519_KEY_BYTES - 1]),
            ssh_string(b"ssh:example"),
        ],
    );
    assert!(
        parse_public_key(key_line("sk-ssh-ed25519@openssh.com", &bad_sk_ed, "").as_bytes())
            .is_err()
    );

    let sk_ecdsa = key_blob(
        "sk-ecdsa-sha2-nistp256@openssh.com",
        &[
            ssh_string(b"nistp256"),
            ssh_string(&point),
            ssh_string(b"ssh:example"),
        ],
    );
    let parsed = parse_public_key(
        key_line("sk-ecdsa-sha2-nistp256@openssh.com", &sk_ecdsa, "sk").as_bytes(),
    )
    .unwrap();
    assert_eq!(parsed["bits"], 256);
    assert_eq!(parsed["fields"]["curve"], "nistp256");
    assert_eq!(parsed["fields"]["point"], hex(&point));
    assert_eq!(parsed["fields"]["application"], "ssh:example");

    let bad_sk_ecdsa = key_blob(
        "sk-ecdsa-sha2-nistp256@openssh.com",
        &[
            ssh_string(b"nistp384"),
            ssh_string(&point),
            ssh_string(b"ssh:example"),
        ],
    );
    assert!(
        parse_public_key(
            key_line("sk-ecdsa-sha2-nistp256@openssh.com", &bad_sk_ecdsa, "").as_bytes()
        )
        .is_err()
    );
}

#[test]
fn preserves_unknown_key_types_and_rejects_invalid_utf8_strings() {
    let blob = key_blob("ssh-future@example.com", &[vec![0xde, 0xad, 0xbe, 0xef]]);
    let parsed =
        parse_public_key(key_line("ssh-future@example.com", &blob, "future").as_bytes()).unwrap();
    assert_eq!(parsed["key_type"], "ssh-future@example.com");
    assert_eq!(parsed["bits"], 0);
    assert_eq!(parsed["fields"]["remaining"], "deadbeef");

    let invalid_application = key_blob(
        "sk-ssh-ed25519@openssh.com",
        &[ssh_string(&[0x55; ED25519_KEY_BYTES]), ssh_string(&[0xff])],
    );
    let error = parse_public_key(
        key_line("sk-ssh-ed25519@openssh.com", &invalid_application, "").as_bytes(),
    )
    .unwrap_err();
    assert!(error.contains("UTF-8"), "{error}");
}
