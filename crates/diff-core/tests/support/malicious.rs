//! Shared adversarial / malformed-input test utilities.
//!
//! Included by parser unit tests (and integration cases) through `#[path]`
//! like the other test builders. The helpers generate deterministic hostile
//! variants (truncated headers, byte corruption, integer boundary fields,
//! oversized lengths, trailing data) and run arbitrary byte-slice parsers
//! without letting a panic escape as an unstructured test abort.
#![allow(dead_code)]

use std::any::Any;
use std::fmt::Debug;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// The main classes of malformed input the parser test suites exercise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MalformedKind {
    TruncatedHeader,
    TruncatedBody,
    CorruptedOffset,
    IntegerBoundary,
    OversizedLength,
    CyclicReference,
    DuplicateRecord,
    BadNesting,
    CorruptCompression,
    BadChecksum,
    TrailingData,
}

impl MalformedKind {
    pub const ALL: &'static [MalformedKind] = &[
        MalformedKind::TruncatedHeader,
        MalformedKind::TruncatedBody,
        MalformedKind::CorruptedOffset,
        MalformedKind::IntegerBoundary,
        MalformedKind::OversizedLength,
        MalformedKind::CyclicReference,
        MalformedKind::DuplicateRecord,
        MalformedKind::BadNesting,
        MalformedKind::CorruptCompression,
        MalformedKind::BadChecksum,
        MalformedKind::TrailingData,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::TruncatedHeader => "truncated-header",
            Self::TruncatedBody => "truncated-body",
            Self::CorruptedOffset => "corrupted-offset",
            Self::IntegerBoundary => "integer-boundary",
            Self::OversizedLength => "oversized-length",
            Self::CyclicReference => "cyclic-reference",
            Self::DuplicateRecord => "duplicate-record",
            Self::BadNesting => "bad-nesting",
            Self::CorruptCompression => "corrupt-compression",
            Self::BadChecksum => "bad-checksum",
            Self::TrailingData => "trailing-data",
        }
    }
}

/// A single named malformed input.
#[derive(Debug, Clone)]
pub struct MalformedCase {
    pub kind: MalformedKind,
    pub label: String,
    pub bytes: Vec<u8>,
}

impl MalformedCase {
    pub fn new(kind: MalformedKind, label: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            kind,
            label: label.into(),
            bytes: bytes.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endian {
    Little,
    Big,
}

/// Describes an integer header/table field that can be overwritten with
/// boundary values to exercise offset/length/count checks.
#[derive(Debug, Clone, Copy)]
pub struct FieldSpec {
    pub name: &'static str,
    pub offset: usize,
    pub width: u8,
    pub endian: Endian,
}

impl FieldSpec {
    pub const fn le(name: &'static str, offset: usize, width: u8) -> Self {
        Self {
            name,
            offset,
            width,
            endian: Endian::Little,
        }
    }

    pub const fn be(name: &'static str, offset: usize, width: u8) -> Self {
        Self {
            name,
            offset,
            width,
            endian: Endian::Big,
        }
    }
}

/// Integer boundary values for a field of `width` bytes.
pub fn boundary_values(width: u8) -> &'static [u64] {
    match width {
        1 => &[0x00, 0x01, 0x7f, 0x80, 0xfe, 0xff],
        2 => &[0x0000, 0x0001, 0x7fff, 0x8000, 0xfffe, 0xffff],
        4 => &[
            0x0000_0000,
            0x0000_0001,
            0x7fff_ffff,
            0x8000_0000,
            0xffff_fffe,
            0xffff_ffff,
        ],
        8 => &[
            0x0000_0000_0000_0000,
            0x0000_0000_0000_0001,
            0x7fff_ffff_ffff_ffff,
            0x8000_0000_0000_0000,
            0xffff_ffff_ffff_fffe,
            0xffff_ffff_ffff_ffff,
        ],
        _ => &[0],
    }
}

/// Writes `value` into `bytes` according to `spec`. Out-of-range offsets and
/// unsupported widths return `false` instead of panicking.
pub fn write_field(bytes: &mut [u8], spec: Option<FieldSpec>, value: u64) -> bool {
    let Some(spec) = spec else {
        return false;
    };
    if !matches!(spec.width, 1 | 2 | 4 | 8) {
        return false;
    }
    let width = usize::from(spec.width);
    let Some(end) = spec.offset.checked_add(width) else {
        return false;
    };
    let Some(slot) = bytes.get_mut(spec.offset..end) else {
        return false;
    };
    match spec.width {
        1 => slot[0] = value as u8,
        2 => match spec.endian {
            Endian::Little => slot.copy_from_slice(&(value as u16).to_le_bytes()),
            Endian::Big => slot.copy_from_slice(&(value as u16).to_be_bytes()),
        },
        4 => match spec.endian {
            Endian::Little => slot.copy_from_slice(&(value as u32).to_le_bytes()),
            Endian::Big => slot.copy_from_slice(&(value as u32).to_be_bytes()),
        },
        8 => match spec.endian {
            Endian::Little => slot.copy_from_slice(&value.to_le_bytes()),
            Endian::Big => slot.copy_from_slice(&value.to_be_bytes()),
        },
        _ => return false,
    }
    true
}

/// Deterministic offsets worth flipping for a seed of `len` bytes.
pub fn deterministic_offsets(len: usize) -> Vec<usize> {
    let mut offsets = Vec::new();
    for offset in [
        0usize, 1, 2, 3, 4, 7, 8, 12, 16, 24, 31, 32, 48, 64, 127, 128, 255, 256,
    ] {
        if offset < len {
            offsets.push(offset);
        }
    }
    for offset in [len / 4, len / 2, len.saturating_mul(3) / 4] {
        if offset < len {
            offsets.push(offset);
        }
    }
    if len > 0 {
        offsets.push(len - 1);
    }
    offsets.sort_unstable();
    offsets.dedup();
    offsets
}

fn truncation_cut_points(len: usize) -> Vec<usize> {
    let mut cuts = Vec::new();
    for cut in [
        0usize, 1, 2, 3, 4, 7, 8, 12, 16, 24, 32, 48, 64, 128, 256, 512,
    ] {
        if cut < len {
            cuts.push(cut);
        }
    }
    for cut in [
        len / 4,
        len / 2,
        len.saturating_mul(3) / 4,
        len.saturating_sub(1),
    ] {
        if cut < len {
            cuts.push(cut);
        }
    }
    cuts.sort_unstable();
    cuts.dedup();
    cuts
}

/// Builder for a deterministic malformed-input corpus for one parser.
#[derive(Debug, Clone, Default)]
pub struct MalformedCorpus {
    pub cases: Vec<MalformedCase>,
}

impl MalformedCorpus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.cases.is_empty()
    }

    pub fn len(&self) -> usize {
        self.cases.len()
    }

    pub fn add(
        &mut self,
        kind: MalformedKind,
        label: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) {
        self.cases.push(MalformedCase::new(kind, label, bytes));
    }

    pub fn add_truncation(
        &mut self,
        kind: MalformedKind,
        label: impl Into<String>,
        seed: &[u8],
        length: usize,
    ) {
        let length = length.min(seed.len());
        self.add(kind, label, seed[..length].to_vec());
    }

    /// Adds truncated variants at the standard header/body cut points.
    pub fn add_truncations(&mut self, seed: &[u8]) {
        for cut in truncation_cut_points(seed.len()) {
            let kind = if cut <= 64 {
                MalformedKind::TruncatedHeader
            } else {
                MalformedKind::TruncatedBody
            };
            self.add(
                kind,
                format!("truncated at {cut} bytes"),
                seed[..cut].to_vec(),
            );
        }
    }

    /// Adds one XOR-0xff mutation for every valid offset in `offsets`.
    pub fn add_byte_flips(&mut self, seed: &[u8], offsets: &[usize]) {
        for &offset in offsets {
            if offset >= seed.len() {
                continue;
            }
            let mut bytes = seed.to_vec();
            bytes[offset] ^= 0xff;
            self.add(
                MalformedKind::CorruptedOffset,
                format!("byte 0x{offset:x} xor 0xff"),
                bytes,
            );
        }
    }

    pub fn add_corrupt_byte(
        &mut self,
        kind: MalformedKind,
        label: impl Into<String>,
        seed: &[u8],
        offset: usize,
        value: u8,
    ) {
        if offset >= seed.len() {
            return;
        }
        let mut bytes = seed.to_vec();
        bytes[offset] = value;
        self.add(kind, label, bytes);
    }

    pub fn add_patch(
        &mut self,
        kind: MalformedKind,
        label: impl Into<String>,
        seed: &[u8],
        offset: usize,
        replacement: &[u8],
    ) {
        let Some(end) = offset.checked_add(replacement.len()) else {
            return;
        };
        if end > seed.len() {
            return;
        }
        let mut bytes = seed.to_vec();
        bytes[offset..end].copy_from_slice(replacement);
        self.add(kind, label, bytes);
    }

    pub fn add_trailing(&mut self, seed: &[u8], suffix: &[u8]) {
        let mut bytes = seed.to_vec();
        bytes.extend_from_slice(suffix);
        self.add(MalformedKind::TrailingData, "appended trailing data", bytes);
    }

    /// Adds explicit values for one field.
    pub fn add_field_values(
        &mut self,
        seed: &[u8],
        kind: MalformedKind,
        spec: FieldSpec,
        values: &[u64],
    ) {
        for &value in values {
            let mut bytes = seed.to_vec();
            if write_field(&mut bytes, Some(spec), value) {
                self.add(
                    kind,
                    format!("{} = 0x{value:x} (width {})", spec.name, spec.width),
                    bytes,
                );
            }
        }
    }

    /// Adds all integer boundary values for each field.
    pub fn add_field_boundaries(&mut self, seed: &[u8], fields: &[FieldSpec]) {
        for spec in fields {
            self.add_field_values(
                seed,
                MalformedKind::IntegerBoundary,
                *spec,
                boundary_values(spec.width),
            );
        }
    }

    /// Adds length-mismatch values (larger than/smaller than the seed) for
    /// declared length or count fields.
    pub fn add_length_mismatches(&mut self, seed: &[u8], fields: &[FieldSpec]) {
        let seed_len = seed.len() as u64;
        for spec in fields {
            let values = [
                0,
                1,
                seed_len.saturating_add(1),
                seed_len.saturating_mul(2).saturating_add(1),
                u32::MAX as u64,
                u64::MAX,
            ];
            self.add_field_values(seed, MalformedKind::OversizedLength, *spec, &values);
        }
    }

    /// Adds a set of generic mutations commonly expected to be handled by any
    /// bounded binary parser: truncations, byte corruption, field boundaries,
    /// length mismatches and trailing data.
    pub fn add_standard_suite(&mut self, seed: &[u8], fields: &[FieldSpec]) {
        self.add_truncations(seed);
        self.add_byte_flips(seed, &deterministic_offsets(seed.len()));
        self.add_field_boundaries(seed, fields);
        self.add_length_mismatches(seed, fields);
        self.add_trailing(seed, &[0x00]);
        self.add_trailing(seed, b"JUNK");
    }
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

/// Runs a parser while catching panics so corrupted inputs are reported as
/// data instead of tearing down the harness.
pub fn invoke_parser<T>(
    parser: &impl Fn(&[u8]) -> Result<T, String>,
    bytes: &[u8],
) -> std::result::Result<Result<T, String>, String> {
    catch_unwind(AssertUnwindSafe(|| parser(bytes)))
        .map_err(|payload| panic_payload_message(payload.as_ref()))
}

/// Asserts the seed parses successfully and returns its value.
pub fn assert_valid_parses<T>(
    format: &str,
    seed: &[u8],
    parser: impl Fn(&[u8]) -> Result<T, String>,
) -> T {
    match invoke_parser(&parser, seed) {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => panic!("{format}: valid seed rejected: {error}"),
        Err(panic) => panic!("{format}: parser panicked on valid seed: {panic}"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// Every case in the corpus is malformed and must be rejected.
    Reject,
    /// Cases may be accepted (e.g. checksums reported as invalid) but must
    /// never panic or otherwise escape the parser boundary.
    Any,
}

/// Runs every case through the parser and reports all failures together.
pub fn assert_cases<T: Debug>(
    format: &str,
    cases: &[MalformedCase],
    parser: &impl Fn(&[u8]) -> Result<T, String>,
    expect: Expect,
) {
    let mut failures = Vec::new();
    for case in cases {
        match invoke_parser(parser, &case.bytes) {
            Err(panic) => failures.push(format!(
                "{format} [{}] {} ({} bytes): parser panicked: {panic}",
                case.kind.label(),
                case.label,
                case.bytes.len()
            )),
            Ok(Ok(_)) if expect == Expect::Reject => failures.push(format!(
                "{format} [{}] {} ({} bytes): malformed input was accepted",
                case.kind.label(),
                case.label,
                case.bytes.len()
            )),
            Ok(Ok(_)) | Ok(Err(_)) => {}
        }
    }
    assert!(
        failures.is_empty(),
        "{} malformed-input failure(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

pub fn assert_rejected<T: Debug>(
    format: &str,
    cases: &[MalformedCase],
    parser: impl Fn(&[u8]) -> Result<T, String>,
) {
    assert_cases(format, cases, &parser, Expect::Reject);
}

pub fn assert_resilient<T: Debug>(
    format: &str,
    cases: &[MalformedCase],
    parser: impl Fn(&[u8]) -> Result<T, String>,
) {
    assert_cases(format, cases, &parser, Expect::Any);
}

/// Convenience audit entry point: validates the seed, then runs a standard
/// generic hostile corpus against the parser and ensures no panic escapes.
pub fn audit_parser<T: Debug>(
    format: &str,
    seed: &[u8],
    fields: &[FieldSpec],
    parser: impl Fn(&[u8]) -> Result<T, String>,
) {
    let _ = assert_valid_parses(format, seed, &parser);
    let mut corpus = MalformedCorpus::new();
    corpus.add_standard_suite(seed, fields);
    assert_resilient(format, &corpus.cases, &parser);
}

/// Asserts the standard corpus is rejected in addition to never panicking.
/// Use for truncated headers and other unambiguously invalid mutations.
pub fn audit_parser_rejecting<T: Debug>(
    format: &str,
    seed: &[u8],
    fields: &[FieldSpec],
    parser: impl Fn(&[u8]) -> Result<T, String>,
) {
    let _ = assert_valid_parses(format, seed, &parser);
    let mut corpus = MalformedCorpus::new();
    corpus.add_standard_suite(seed, fields);
    assert_rejected(format, &corpus.cases, &parser);
}
