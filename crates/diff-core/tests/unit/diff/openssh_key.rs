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

fn ssh_u64(value: u64) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

fn ssh_u32(value: u32) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

fn encode_options(options: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in options {
        out.extend_from_slice(&ssh_string(name.as_bytes()));
        out.extend_from_slice(&ssh_string(data));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn cert_blob(
    key_type: &str,
    public_key_fields: &[Vec<u8>],
    nonce: &[u8],
    serial: u64,
    cert_type: u32,
    key_id: &str,
    principals: &[&str],
    valid_after: u64,
    valid_before: u64,
    critical_options: &[(&str, &[u8])],
    extensions: &[(&str, &[u8])],
    reserved: &[u8],
    signature_key_blob: &[u8],
    signature_algorithm: &str,
    signature: &[u8],
) -> Vec<u8> {
    let mut blob = ssh_string(key_type.as_bytes());
    blob.extend_from_slice(&ssh_string(nonce));
    for field in public_key_fields {
        blob.extend_from_slice(field);
    }
    blob.extend_from_slice(&ssh_u64(serial));
    blob.extend_from_slice(&ssh_u32(cert_type));
    blob.extend_from_slice(&ssh_string(key_id.as_bytes()));
    let mut principals_blob = Vec::new();
    for principal in principals {
        principals_blob.extend_from_slice(&ssh_string(principal.as_bytes()));
    }
    blob.extend_from_slice(&ssh_string(&principals_blob));
    blob.extend_from_slice(&ssh_u64(valid_after));
    blob.extend_from_slice(&ssh_u64(valid_before));
    blob.extend_from_slice(&ssh_string(&encode_options(critical_options)));
    blob.extend_from_slice(&ssh_string(&encode_options(extensions)));
    blob.extend_from_slice(&ssh_string(reserved));
    blob.extend_from_slice(&ssh_string(signature_key_blob));
    let mut signature_blob = ssh_string(signature_algorithm.as_bytes());
    signature_blob.extend_from_slice(&ssh_string(signature));
    blob.extend_from_slice(&ssh_string(&signature_blob));
    blob
}

#[test]
fn parses_openssh_ed25519_certificate() {
    let user_key = [0x66; ED25519_KEY_BYTES];
    let ca_key = [0x77; ED25519_KEY_BYTES];
    let ca_blob = ed25519_blob(&ca_key);
    let blob = cert_blob(
        "ssh-ed25519-cert-v01@openssh.com",
        &[ssh_string(&user_key)],
        b"nonce123",
        0x0102_0304_0506_0708,
        1,
        "alice@example",
        &["alice", "10.0.0.1"],
        1_700_000_000,
        1_800_000_000,
        &[("force-command", b"ls -la"), ("verify-required", b"")],
        &[("permit-pty", b""), ("permit-user-rc", b"")],
        b"reserved-data",
        &ca_blob,
        "ssh-ed25519",
        &[0xaa, 0xbb, 0xcc],
    );
    let parsed = parse_public_key(
        key_line("ssh-ed25519-cert-v01@openssh.com", &blob, "cert comment").as_bytes(),
    )
    .unwrap();

    assert_eq!(parsed["format"], "openssh-key");
    assert_eq!(parsed["key_type"], "ssh-ed25519-cert-v01@openssh.com");
    assert_eq!(parsed["bits"], 256);
    assert_eq!(parsed["comment"], "cert comment");
    assert_eq!(parsed["fields"]["key"], hex(&user_key));
    assert!(parsed.get("options").is_none());
    assert_eq!(
        parsed["fingerprint"],
        format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(&blob)))
    );

    let certificate = &parsed["certificate"];
    assert_eq!(certificate["nonce"], hex(b"nonce123"));
    assert_eq!(certificate["serial"], 0x0102_0304_0506_0708u64);
    assert_eq!(certificate["cert_type"], "user");
    assert_eq!(certificate["key_id"], "alice@example");
    let principals = certificate["valid_principals"].as_array().unwrap();
    assert_eq!(principals.len(), 2);
    assert_eq!(principals[0], "alice");
    assert_eq!(principals[1], "10.0.0.1");
    assert_eq!(certificate["valid_after"], 1_700_000_000u64);
    assert_eq!(certificate["valid_before"], 1_800_000_000u64);
    assert_eq!(
        certificate["critical_options"]["force-command"],
        hex(b"ls -la")
    );
    assert_eq!(certificate["critical_options"]["verify-required"], "");
    assert_eq!(certificate["extensions"]["permit-pty"], "");
    assert_eq!(certificate["extensions"]["permit-user-rc"], "");
    assert_eq!(certificate["reserved"], hex(b"reserved-data"));
    assert_eq!(certificate["signature_key"]["key_type"], "ssh-ed25519");
    assert_eq!(certificate["signature_key"]["bits"], 256);
    assert_eq!(certificate["signature_key"]["fields"]["key"], hex(&ca_key));
    assert_eq!(
        certificate["signature_key"]["fingerprint"],
        format!(
            "SHA256:{}",
            STANDARD_NO_PAD.encode(Sha256::digest(&ca_blob))
        )
    );
    assert_eq!(certificate["signature"]["algorithm"], "ssh-ed25519");
    assert_eq!(certificate["signature"]["blob_hex"], "aabbcc");

    let encoded = BASE64.encode(&blob);
    let with_options = format!("restrict ssh-ed25519-cert-v01@openssh.com {encoded} laptop");
    let parsed = parse_public_key(with_options.as_bytes()).unwrap();
    assert_eq!(parsed["options"], "restrict");
    assert_eq!(parsed["comment"], "laptop");
    assert_eq!(parsed["certificate"]["key_id"], "alice@example");
}

#[test]
fn parses_other_openssh_certificate_key_types() {
    let ca_key = [0x55; ED25519_KEY_BYTES];
    let ca_blob = ed25519_blob(&ca_key);

    let rsa_fields = [
        ssh_mpint_positive(&[0x01, 0x00, 0x01]),
        ssh_mpint_positive(&[0xc3, 0x01, 0xff]),
    ];
    let rsa_blob = cert_blob(
        "ssh-rsa-cert-v01@openssh.com",
        &rsa_fields,
        b"n",
        7,
        2,
        "host",
        &["host.example"],
        10,
        20,
        &[],
        &[],
        &[],
        &ca_blob,
        "ssh-ed25519",
        &[1],
    );
    let rsa = parse_public_key(key_line("ssh-rsa-cert-v01@openssh.com", &rsa_blob, "").as_bytes())
        .unwrap();
    assert_eq!(rsa["bits"], 24);
    assert_eq!(rsa["fields"]["e"], "010001");
    assert_eq!(rsa["fields"]["n"], "c301ff");
    assert_eq!(rsa["certificate"]["serial"], 7);
    assert_eq!(rsa["certificate"]["cert_type"], "host");
    assert_eq!(rsa["certificate"]["valid_principals"][0], "host.example");

    let unknown_type_blob = cert_blob(
        "ssh-rsa-cert-v01@openssh.com",
        &rsa_fields,
        b"n",
        8,
        99,
        "unknown",
        &[],
        10,
        20,
        &[],
        &[],
        &[],
        &ca_blob,
        "ssh-ed25519",
        &[2],
    );
    let unknown = parse_public_key(
        key_line("ssh-rsa-cert-v01@openssh.com", &unknown_type_blob, "").as_bytes(),
    )
    .unwrap();
    assert_eq!(unknown["certificate"]["cert_type"], 99);

    let p = vec![0xff; 128];
    let dss_fields = [
        ssh_mpint_positive(&p),
        ssh_mpint_positive(&[0xab]),
        ssh_mpint_positive(&[0x02]),
        ssh_mpint_positive(&[0xcd]),
    ];
    let dss_blob = cert_blob(
        "ssh-dss-cert-v01@openssh.com",
        &dss_fields,
        b"n",
        9,
        2,
        "dss",
        &[],
        10,
        20,
        &[],
        &[],
        &[],
        &ca_blob,
        "ssh-ed25519",
        &[3],
    );
    let dss = parse_public_key(key_line("ssh-dss-cert-v01@openssh.com", &dss_blob, "").as_bytes())
        .unwrap();
    assert_eq!(dss["bits"], 1024);
    assert_eq!(dss["fields"]["q"], "ab");
    assert_eq!(dss["fields"]["g"], "02");
    assert_eq!(dss["fields"]["y"], "cd");

    let point = uncompressed_point(32);
    let ecdsa_fields = [ssh_string(b"nistp256"), ssh_string(&point)];
    let ecdsa_blob = cert_blob(
        "ecdsa-sha2-nistp256-cert-v01@openssh.com",
        &ecdsa_fields,
        b"n",
        10,
        2,
        "ecdsa",
        &["host"],
        10,
        20,
        &[],
        &[],
        &[],
        &ca_blob,
        "ssh-ed25519",
        &[4],
    );
    let ecdsa = parse_public_key(
        key_line("ecdsa-sha2-nistp256-cert-v01@openssh.com", &ecdsa_blob, "").as_bytes(),
    )
    .unwrap();
    assert_eq!(ecdsa["bits"], 256);
    assert_eq!(ecdsa["fields"]["curve"], "nistp256");
    assert_eq!(ecdsa["fields"]["point"], hex(&point));

    let sk_ed25519_fields = [
        ssh_string(&[0x44; ED25519_KEY_BYTES]),
        ssh_string(b"ssh:example"),
    ];
    let sk_ed25519_blob = cert_blob(
        "sk-ssh-ed25519-cert-v01@openssh.com",
        &sk_ed25519_fields,
        b"n",
        11,
        1,
        "sk-ed",
        &["alice"],
        10,
        20,
        &[],
        &[],
        &[],
        &ca_blob,
        "ssh-ed25519",
        &[5],
    );
    let sk_ed25519 = parse_public_key(
        key_line("sk-ssh-ed25519-cert-v01@openssh.com", &sk_ed25519_blob, "").as_bytes(),
    )
    .unwrap();
    assert_eq!(sk_ed25519["bits"], 256);
    assert_eq!(sk_ed25519["fields"]["key"], hex(&[0x44; ED25519_KEY_BYTES]));
    assert_eq!(sk_ed25519["fields"]["application"], "ssh:example");

    let sk_ecdsa_fields = [
        ssh_string(b"nistp256"),
        ssh_string(&point),
        ssh_string(b"ssh:example"),
    ];
    let sk_ecdsa_blob = cert_blob(
        "sk-ecdsa-sha2-nistp256-cert-v01@openssh.com",
        &sk_ecdsa_fields,
        b"n",
        12,
        1,
        "sk-ecdsa",
        &["alice"],
        10,
        20,
        &[],
        &[],
        &[],
        &ca_blob,
        "ssh-ed25519",
        &[6],
    );
    let sk_ecdsa = parse_public_key(
        key_line(
            "sk-ecdsa-sha2-nistp256-cert-v01@openssh.com",
            &sk_ecdsa_blob,
            "",
        )
        .as_bytes(),
    )
    .unwrap();
    assert_eq!(sk_ecdsa["bits"], 256);
    assert_eq!(sk_ecdsa["fields"]["curve"], "nistp256");
    assert_eq!(sk_ecdsa["fields"]["point"], hex(&point));
    assert_eq!(sk_ecdsa["fields"]["application"], "ssh:example");
}

#[test]
fn rejects_malformed_openssh_certificates_and_preserves_plain_keys() {
    let ca_blob = ed25519_blob(&[0x55; ED25519_KEY_BYTES]);
    let user_key = [0x66; ED25519_KEY_BYTES];
    let blob = cert_blob(
        "ssh-ed25519-cert-v01@openssh.com",
        &[ssh_string(&user_key)],
        b"n",
        7,
        1,
        "id",
        &["alice"],
        10,
        20,
        &[],
        &[("permit-pty", b"")],
        &[],
        &ca_blob,
        "ssh-ed25519",
        &[1],
    );

    let mut truncated = blob.clone();
    truncated.pop();
    let error =
        parse_public_key(key_line("ssh-ed25519-cert-v01@openssh.com", &truncated, "").as_bytes())
            .unwrap_err();
    assert!(error.contains("truncated"), "{error}");

    let mut trailing = blob.clone();
    trailing.push(0);
    let error =
        parse_public_key(key_line("ssh-ed25519-cert-v01@openssh.com", &trailing, "").as_bytes())
            .unwrap_err();
    assert!(error.contains("trailing"), "{error}");

    let duplicate = cert_blob(
        "ssh-ed25519-cert-v01@openssh.com",
        &[ssh_string(&user_key)],
        b"n",
        7,
        1,
        "id",
        &["alice"],
        10,
        20,
        &[],
        &[("permit-pty", b""), ("permit-pty", b"")],
        &[],
        &ca_blob,
        "ssh-ed25519",
        &[1],
    );
    let error =
        parse_public_key(key_line("ssh-ed25519-cert-v01@openssh.com", &duplicate, "").as_bytes())
            .unwrap_err();
    assert!(error.contains("duplicate"), "{error}");

    let nested = cert_blob(
        "ssh-ed25519-cert-v01@openssh.com",
        &[ssh_string(&user_key)],
        b"n",
        7,
        1,
        "id",
        &["alice"],
        10,
        20,
        &[],
        &[],
        &[],
        &blob,
        "ssh-ed25519",
        &[1],
    );
    let error =
        parse_public_key(key_line("ssh-ed25519-cert-v01@openssh.com", &nested, "").as_bytes())
            .unwrap_err();
    assert!(error.contains("nested"), "{error}");

    let mismatched_ecdsa = cert_blob(
        "ecdsa-sha2-nistp256-cert-v01@openssh.com",
        &[ssh_string(b"nistp384"), ssh_string(&uncompressed_point(48))],
        b"n",
        7,
        2,
        "id",
        &["host"],
        10,
        20,
        &[],
        &[],
        &[],
        &ca_blob,
        "ssh-ed25519",
        &[1],
    );
    let error = parse_public_key(
        key_line(
            "ecdsa-sha2-nistp256-cert-v01@openssh.com",
            &mismatched_ecdsa,
            "",
        )
        .as_bytes(),
    )
    .unwrap_err();
    assert!(error.contains("curve"), "{error}");

    let plain =
        parse_public_key(key_line("ssh-ed25519", &ed25519_blob(&user_key), "plain").as_bytes())
            .unwrap();
    assert!(plain.get("certificate").is_none());
    assert_eq!(plain["bits"], 256);
}

#[allow(clippy::too_many_arguments)]
fn cert_blob_with_raw_signature(
    key_type: &str,
    public_key_fields: &[Vec<u8>],
    nonce: &[u8],
    serial: u64,
    cert_type: u32,
    key_id: &str,
    principals: &[&str],
    valid_after: u64,
    valid_before: u64,
    critical_options: &[(&str, &[u8])],
    extensions: &[(&str, &[u8])],
    reserved: &[u8],
    signature_key_blob: &[u8],
    signature_blob: &[u8],
) -> Vec<u8> {
    let mut blob = ssh_string(key_type.as_bytes());
    blob.extend_from_slice(&ssh_string(nonce));
    for field in public_key_fields {
        blob.extend_from_slice(field);
    }
    blob.extend_from_slice(&ssh_u64(serial));
    blob.extend_from_slice(&ssh_u32(cert_type));
    blob.extend_from_slice(&ssh_string(key_id.as_bytes()));
    let mut principals_blob = Vec::new();
    for principal in principals {
        principals_blob.extend_from_slice(&ssh_string(principal.as_bytes()));
    }
    blob.extend_from_slice(&ssh_string(&principals_blob));
    blob.extend_from_slice(&ssh_u64(valid_after));
    blob.extend_from_slice(&ssh_u64(valid_before));
    blob.extend_from_slice(&ssh_string(&encode_options(critical_options)));
    blob.extend_from_slice(&ssh_string(&encode_options(extensions)));
    blob.extend_from_slice(&ssh_string(reserved));
    blob.extend_from_slice(&ssh_string(signature_key_blob));
    blob.extend_from_slice(&ssh_string(signature_blob));
    blob
}

fn sk_signature_blob(
    algorithm: &str,
    signature: &[u8],
    flags: u8,
    counter: u32,
    webauthn: Option<(&str, &str, &[u8])>,
) -> Vec<u8> {
    let mut blob = ssh_string(algorithm.as_bytes());
    blob.extend_from_slice(&ssh_string(signature));
    blob.push(flags);
    blob.extend_from_slice(&ssh_u32(counter));
    if let Some((origin, client_data, extensions)) = webauthn {
        blob.extend_from_slice(&ssh_string(origin.as_bytes()));
        blob.extend_from_slice(&ssh_string(client_data.as_bytes()));
        blob.extend_from_slice(&ssh_string(extensions));
    }
    blob
}

#[test]
fn parses_p384_security_key_types_and_certificates() {
    let point = uncompressed_point(48);
    let p384 = key_blob(
        "sk-ecdsa-sha2-nistp384@openssh.com",
        &[
            ssh_string(b"nistp384"),
            ssh_string(&point),
            ssh_string(b"ssh:example"),
        ],
    );
    let parsed =
        parse_public_key(key_line("sk-ecdsa-sha2-nistp384@openssh.com", &p384, "p384").as_bytes())
            .unwrap();
    assert_eq!(parsed["bits"], 384);
    assert_eq!(parsed["fields"]["curve"], "nistp384");
    assert_eq!(parsed["fields"]["point"], hex(&point));
    assert_eq!(parsed["fields"]["application"], "ssh:example");

    let ca_blob = ed25519_blob(&[0x55; ED25519_KEY_BYTES]);
    let cert = cert_blob(
        "sk-ecdsa-sha2-nistp384-cert-v01@openssh.com",
        &[
            ssh_string(b"nistp384"),
            ssh_string(&point),
            ssh_string(b"ssh:example"),
        ],
        b"n",
        13,
        1,
        "sk-p384",
        &["alice"],
        10,
        20,
        &[],
        &[],
        &[],
        &ca_blob,
        "ssh-ed25519",
        &[7],
    );
    let parsed = parse_public_key(
        key_line("sk-ecdsa-sha2-nistp384-cert-v01@openssh.com", &cert, "").as_bytes(),
    )
    .unwrap();
    assert_eq!(parsed["bits"], 384);
    assert_eq!(parsed["fields"]["curve"], "nistp384");
    assert_eq!(parsed["fields"]["point"], hex(&point));
    assert_eq!(parsed["fields"]["application"], "ssh:example");
    assert_eq!(parsed["certificate"]["serial"], 13);

    let bad_curve = key_blob(
        "sk-ecdsa-sha2-nistp256@openssh.com",
        &[
            ssh_string(b"nistp384"),
            ssh_string(&point),
            ssh_string(b"ssh:example"),
        ],
    );
    assert!(
        parse_public_key(key_line("sk-ecdsa-sha2-nistp256@openssh.com", &bad_curve, "").as_bytes())
            .is_err()
    );
    let unsupported = key_blob(
        "sk-ecdsa-sha2-nistp521@openssh.com",
        &[
            ssh_string(b"nistp521"),
            ssh_string(&uncompressed_point(66)),
            ssh_string(b"ssh:example"),
        ],
    );
    assert!(
        parse_public_key(
            key_line("sk-ecdsa-sha2-nistp521@openssh.com", &unsupported, "").as_bytes()
        )
        .is_err()
    );
}

#[test]
fn models_security_key_signature_flags_counters_and_webauthn_fields() {
    let ca_blob = ed25519_blob(&[0x55; ED25519_KEY_BYTES]);
    let user_key = [0x66; ED25519_KEY_BYTES];

    let ed_signature = sk_signature_blob("sk-ssh-ed25519@openssh.com", &[0x99; 64], 0x05, 42, None);
    let cert = cert_blob_with_raw_signature(
        "sk-ssh-ed25519-cert-v01@openssh.com",
        &[ssh_string(&user_key), ssh_string(b"ssh:example")],
        b"n",
        14,
        1,
        "sk-ed",
        &["alice"],
        10,
        20,
        &[],
        &[],
        &[],
        &ca_blob,
        &ed_signature,
    );
    let parsed =
        parse_public_key(key_line("sk-ssh-ed25519-cert-v01@openssh.com", &cert, "").as_bytes())
            .unwrap();
    let signature = &parsed["certificate"]["signature"];
    assert_eq!(signature["algorithm"], "sk-ssh-ed25519@openssh.com");
    assert_eq!(signature["blob_hex"], hex(&[0x99; 64]));
    assert_eq!(signature["flags"], 5);
    assert_eq!(signature["counter"], 42);
    assert_eq!(signature["user_presence"], true);
    assert_eq!(signature["user_verification"], true);

    let bad_signature = sk_signature_blob("sk-ssh-ed25519@openssh.com", &[0x99; 63], 0x01, 1, None);
    let bad_cert = cert_blob_with_raw_signature(
        "sk-ssh-ed25519-cert-v01@openssh.com",
        &[ssh_string(&user_key), ssh_string(b"ssh:example")],
        b"n",
        14,
        1,
        "sk-ed",
        &["alice"],
        10,
        20,
        &[],
        &[],
        &[],
        &ca_blob,
        &bad_signature,
    );
    let error =
        parse_public_key(key_line("sk-ssh-ed25519-cert-v01@openssh.com", &bad_cert, "").as_bytes())
            .unwrap_err();
    assert!(error.contains("Ed25519"), "{error}");

    let mut ecdsa_signature_payload = Vec::new();
    ecdsa_signature_payload.extend_from_slice(&ssh_mpint_positive(&[0x80, 0x01]));
    ecdsa_signature_payload.extend_from_slice(&ssh_mpint_positive(&[0x7f, 0xff]));
    let sk_ecdsa_signature = sk_signature_blob(
        "sk-ecdsa-sha2-nistp256@openssh.com",
        &ecdsa_signature_payload,
        0x01,
        9,
        None,
    );
    let point = uncompressed_point(32);
    let cert = cert_blob_with_raw_signature(
        "sk-ecdsa-sha2-nistp256-cert-v01@openssh.com",
        &[
            ssh_string(b"nistp256"),
            ssh_string(&point),
            ssh_string(b"ssh:example"),
        ],
        b"n",
        15,
        1,
        "sk-ecdsa",
        &["alice"],
        10,
        20,
        &[],
        &[],
        &[],
        &ca_blob,
        &sk_ecdsa_signature,
    );
    let parsed = parse_public_key(
        key_line("sk-ecdsa-sha2-nistp256-cert-v01@openssh.com", &cert, "").as_bytes(),
    )
    .unwrap();
    let signature = &parsed["certificate"]["signature"];
    assert_eq!(signature["algorithm"], "sk-ecdsa-sha2-nistp256@openssh.com");
    assert_eq!(signature["r"], "8001");
    assert_eq!(signature["s"], "7fff");
    assert_eq!(signature["flags"], 1);
    assert_eq!(signature["counter"], 9);
    assert_eq!(signature["user_presence"], true);
    assert_eq!(signature["user_verification"], false);

    let webauthn_signature = sk_signature_blob(
        "webauthn-sk-ecdsa-sha2-nistp256-cert-v01@openssh.com",
        &ecdsa_signature_payload,
        0x85,
        77,
        Some((
            "https://example.test",
            "{\"type\":\"webauthn.get\"}",
            b"ext",
        )),
    );
    let cert = cert_blob_with_raw_signature(
        "sk-ecdsa-sha2-nistp256-cert-v01@openssh.com",
        &[
            ssh_string(b"nistp256"),
            ssh_string(&point),
            ssh_string(b"ssh:example"),
        ],
        b"n",
        16,
        1,
        "webauthn",
        &["alice"],
        10,
        20,
        &[],
        &[],
        &[],
        &ca_blob,
        &webauthn_signature,
    );
    let parsed = parse_public_key(
        key_line("sk-ecdsa-sha2-nistp256-cert-v01@openssh.com", &cert, "").as_bytes(),
    )
    .unwrap();
    let signature = &parsed["certificate"]["signature"];
    assert_eq!(
        signature["algorithm"],
        "webauthn-sk-ecdsa-sha2-nistp256-cert-v01@openssh.com"
    );
    assert_eq!(signature["r"], "8001");
    assert_eq!(signature["s"], "7fff");
    assert_eq!(signature["flags"], 0x85);
    assert_eq!(signature["counter"], 77);
    assert_eq!(signature["origin"], "https://example.test");
    assert_eq!(signature["client_data"], "{\"type\":\"webauthn.get\"}");
    assert_eq!(signature["extensions"], hex(b"ext"));
}

#[test]
fn models_ecdsa_signature_parts_and_validates_certificate_option_canonical_form() {
    let ca_blob = ed25519_blob(&[0x55; ED25519_KEY_BYTES]);
    let point = uncompressed_point(32);
    let mut ecdsa_signature_payload = Vec::new();
    ecdsa_signature_payload.extend_from_slice(&ssh_mpint_positive(&[0x01, 0x02]));
    ecdsa_signature_payload.extend_from_slice(&ssh_mpint_positive(&[0x03, 0x04]));
    let mut sig_blob = ssh_string(b"ecdsa-sha2-nistp256");
    sig_blob.extend_from_slice(&ssh_string(&ecdsa_signature_payload));
    let cert = cert_blob_with_raw_signature(
        "ecdsa-sha2-nistp256-cert-v01@openssh.com",
        &[ssh_string(b"nistp256"), ssh_string(&point)],
        b"n",
        17,
        2,
        "ecdsa-ca",
        &["host"],
        10,
        20,
        &[],
        &[],
        &[],
        &ca_blob,
        &sig_blob,
    );
    let parsed = parse_public_key(
        key_line("ecdsa-sha2-nistp256-cert-v01@openssh.com", &cert, "").as_bytes(),
    )
    .unwrap();
    let signature = &parsed["certificate"]["signature"];
    assert_eq!(signature["algorithm"], "ecdsa-sha2-nistp256");
    assert_eq!(signature["r"], "0102");
    assert_eq!(signature["s"], "0304");

    let reversed_options = cert_blob(
        "ssh-ed25519-cert-v01@openssh.com",
        &[ssh_string(&[0x66; ED25519_KEY_BYTES])],
        b"n",
        18,
        1,
        "id",
        &["alice"],
        10,
        20,
        &[],
        &[("permit-user-rc", b""), ("permit-pty", b"")],
        &[],
        &ca_blob,
        "ssh-ed25519",
        &[1],
    );
    let error = parse_public_key(
        key_line("ssh-ed25519-cert-v01@openssh.com", &reversed_options, "").as_bytes(),
    )
    .unwrap_err();
    assert!(error.contains("lexically ordered"), "{error}");

    let nonempty_flag = cert_blob(
        "ssh-ed25519-cert-v01@openssh.com",
        &[ssh_string(&[0x66; ED25519_KEY_BYTES])],
        b"n",
        19,
        1,
        "id",
        &["alice"],
        10,
        20,
        &[("verify-required", b"x")],
        &[],
        &[],
        &ca_blob,
        "ssh-ed25519",
        &[1],
    );
    let error = parse_public_key(
        key_line("ssh-ed25519-cert-v01@openssh.com", &nonempty_flag, "").as_bytes(),
    )
    .unwrap_err();
    assert!(error.contains("empty value"), "{error}");

    let bad_utf8_option = cert_blob(
        "ssh-ed25519-cert-v01@openssh.com",
        &[ssh_string(&[0x66; ED25519_KEY_BYTES])],
        b"n",
        20,
        1,
        "id",
        &["alice"],
        10,
        20,
        &[("force-command", &[0xff])],
        &[],
        &[],
        &ca_blob,
        "ssh-ed25519",
        &[1],
    );
    let error = parse_public_key(
        key_line("ssh-ed25519-cert-v01@openssh.com", &bad_utf8_option, "").as_bytes(),
    )
    .unwrap_err();
    assert!(error.contains("UTF-8"), "{error}");
}
