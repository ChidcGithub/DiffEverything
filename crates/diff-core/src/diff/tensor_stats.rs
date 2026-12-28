//! Bounded numeric summaries for model tensor payloads.
//!
//! Model files are frequently changed by tiny numeric edits that leave the
//! tensor shape and type unchanged. Comparing only whole-tensor digests hides
//! what changed, so this module computes deterministic distribution statistics
//! (range, mean, deviation, non-finite and zero counts) over raw tensor bytes.
//! Large tensors are sampled deterministically with a fixed stride and report
//! `sampled: true` so callers never present sampled figures as exact.

use serde_json::{Map, Number, Value};

/// Maximum number of scalar elements decoded for one tensor summary.
pub const MAX_SAMPLED_ELEMENTS: u64 = 16_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endian {
    Little,
    Big,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarType {
    F64,
    F32,
    F16,
    BF16,
    I64,
    U64,
    I32,
    U32,
    I16,
    U16,
    I8,
    U8,
    Bool,
}

impl ScalarType {
    pub fn bytes(self) -> usize {
        match self {
            Self::F64 | Self::I64 | Self::U64 => 8,
            Self::F32 | Self::I32 | Self::U32 => 4,
            Self::F16 | Self::BF16 | Self::I16 | Self::U16 => 2,
            Self::I8 | Self::U8 | Self::Bool => 1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::F64 => "F64",
            Self::F32 => "F32",
            Self::F16 => "F16",
            Self::BF16 => "BF16",
            Self::I64 => "I64",
            Self::U64 => "U64",
            Self::I32 => "I32",
            Self::U32 => "U32",
            Self::I16 => "I16",
            Self::U16 => "U16",
            Self::I8 => "I8",
            Self::U8 => "U8",
            Self::Bool => "BOOL",
        }
    }
}

#[derive(Debug, Default)]
pub struct StatsAccumulator {
    sampled_elements: u64,
    finite: u64,
    nan: u64,
    pos_inf: u64,
    neg_inf: u64,
    zero: u64,
    min: f64,
    max: f64,
    abs_max: f64,
    mean: f64,
    m2: f64,
    mean_abs: f64,
}

impl StatsAccumulator {
    pub fn new() -> Self {
        Self {
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            ..Self::default()
        }
    }

    pub fn push(&mut self, value: f64) {
        self.sampled_elements = self.sampled_elements.saturating_add(1);
        if value.is_nan() {
            self.nan = self.nan.saturating_add(1);
            return;
        }
        if value.is_infinite() {
            if value.is_sign_positive() {
                self.pos_inf = self.pos_inf.saturating_add(1);
            } else {
                self.neg_inf = self.neg_inf.saturating_add(1);
            }
            return;
        }
        self.finite = self.finite.saturating_add(1);
        if value == 0.0 {
            self.zero = self.zero.saturating_add(1);
        }
        if value < self.min {
            self.min = value;
        }
        if value > self.max {
            self.max = value;
        }
        let absolute = value.abs();
        if absolute > self.abs_max {
            self.abs_max = absolute;
        }
        let count = self.finite as f64;
        let delta = value - self.mean;
        self.mean += delta / count;
        self.m2 += delta * (value - self.mean);
        let abs_delta = absolute - self.mean_abs;
        self.mean_abs += abs_delta / count;
    }

    pub fn sampled_elements(&self) -> u64 {
        self.sampled_elements
    }

    pub fn finish(&self, total_elements: u64, sampled: bool) -> Value {
        let mut map = Map::new();
        map.insert("elements".to_string(), Value::from(total_elements));
        map.insert("finite_count".to_string(), Value::from(self.finite));
        map.insert("nan_count".to_string(), Value::from(self.nan));
        map.insert("pos_inf_count".to_string(), Value::from(self.pos_inf));
        map.insert("neg_inf_count".to_string(), Value::from(self.neg_inf));
        map.insert("zero_count".to_string(), Value::from(self.zero));
        if self.finite > 0 {
            insert_float(&mut map, "min", self.min);
            insert_float(&mut map, "max", self.max);
            insert_float(&mut map, "abs_max", self.abs_max);
            insert_float(&mut map, "mean", self.mean);
            insert_float(&mut map, "mean_abs", self.mean_abs);
            let variance = if self.finite > 1 {
                self.m2 / self.finite as f64
            } else {
                0.0
            };
            insert_float(&mut map, "std", variance.max(0.0).sqrt());
        }
        if sampled {
            map.insert("sampled".to_string(), Value::Bool(true));
            map.insert(
                "sampled_elements".to_string(),
                Value::from(self.sampled_elements),
            );
        }
        Value::Object(map)
    }
}

fn insert_float(map: &mut Map<String, Value>, key: &str, value: f64) {
    if let Some(number) = Number::from_f64(value) {
        map.insert(key.to_string(), Value::Number(number));
    }
}

/// Deterministic sampling step used for summaries and comparisons.
pub(crate) fn sampling_stride(total: u64) -> u64 {
    total.div_ceil(MAX_SAMPLED_ELEMENTS).max(1)
}

/// Summarize a fixed-width raw tensor payload.
///
/// The `value_at` callback is invoked only for deterministically sampled
/// element indices, so callers can gather strided layouts without decoding
/// more than [`MAX_SAMPLED_ELEMENTS`] scalars. Returns `None` when a sampled
/// element cannot be read.
pub(crate) fn summarize_indexed(
    total: u64,
    mut value_at: impl FnMut(u64) -> Option<f64>,
) -> Option<Value> {
    let stride = sampling_stride(total);
    let sampled = stride > 1;
    let mut accumulator = StatsAccumulator::new();
    let mut index = 0u64;
    while index < total {
        accumulator.push(value_at(index)?);
        index = index.saturating_add(stride);
    }
    Some(accumulator.finish(total, sampled))
}

/// Summarize fixed-width raw tensor bytes. Returns `None` when the payload is
/// not an exact multiple of the scalar size.
pub fn summarize_raw(bytes: &[u8], dtype: ScalarType, endian: Endian) -> Option<Value> {
    let width = dtype.bytes();
    if width == 0 || !bytes.len().is_multiple_of(width) {
        return None;
    }
    let total = (bytes.len() / width) as u64;
    summarize_indexed(total, |index| {
        let offset = usize::try_from(index.checked_mul(width as u64)?).ok()?;
        let chunk = bytes.get(offset..offset + width)?;
        Some(decode_scalar(chunk, dtype, endian))
    })
}

pub(crate) fn decode_scalar(bytes: &[u8], dtype: ScalarType, endian: Endian) -> f64 {
    // Kept private to the module; `compare_raw` handles both sides below.
    let u16_value = |slice: &[u8]| -> u16 {
        match endian {
            Endian::Little => u16::from_le_bytes([slice[0], slice[1]]),
            Endian::Big => u16::from_be_bytes([slice[0], slice[1]]),
        }
    };
    let u32_value = |slice: &[u8]| -> u32 {
        match endian {
            Endian::Little => u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]),
            Endian::Big => u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]),
        }
    };
    let u64_value = |slice: &[u8]| -> u64 {
        let mut array = [0u8; 8];
        array.copy_from_slice(slice);
        match endian {
            Endian::Little => u64::from_le_bytes(array),
            Endian::Big => u64::from_be_bytes(array),
        }
    };
    match dtype {
        ScalarType::F64 => f64::from_bits(u64_value(bytes)),
        ScalarType::F32 => f32::from_bits(u32_value(bytes)) as f64,
        ScalarType::F16 => f16_to_f64(u16_value(bytes)),
        ScalarType::BF16 => f32::from_bits(u32::from(u16_value(bytes)) << 16) as f64,
        ScalarType::I64 => u64_value(bytes) as i64 as f64,
        ScalarType::U64 => u64_value(bytes) as f64,
        ScalarType::I32 => u32_value(bytes) as i32 as f64,
        ScalarType::U32 => u32_value(bytes) as f64,
        ScalarType::I16 => u16_value(bytes) as i16 as f64,
        ScalarType::U16 => u16_value(bytes) as f64,
        ScalarType::I8 => bytes[0] as i8 as f64,
        ScalarType::U8 => bytes[0] as f64,
        ScalarType::Bool => f64::from(u8::from(bytes[0] != 0)),
    }
}

pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = (bits >> 10) & 0x1f;
    let mantissa = bits & 0x03ff;
    match exponent {
        0 => {
            if mantissa == 0 {
                sign * 0.0
            } else {
                sign * (mantissa as f32) * 2.0_f32.powi(-24)
            }
        }
        0x1f => {
            if mantissa == 0 {
                sign * f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => sign * (1.0 + mantissa as f32 / 1024.0) * 2.0_f32.powi(i32::from(exponent) - 15),
    }
}

fn f16_to_f64(bits: u16) -> f64 {
    f64::from(f16_to_f32(bits))
}

/// Map a NumPy dtype descriptor (for example `<f4`, `>i8`, `|u1`) to a
/// supported scalar layout.
pub fn numpy_scalar_type(descr: &str) -> Option<(ScalarType, Endian)> {
    let bytes = descr.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let (endian, start) = match bytes[0] {
        b'<' => (Endian::Little, 1),
        b'>' => (Endian::Big, 1),
        b'=' => (
            if cfg!(target_endian = "little") {
                Endian::Little
            } else {
                Endian::Big
            },
            1,
        ),
        b'|' => (Endian::Little, 1),
        _ => (Endian::Little, 0),
    };
    let kind = *bytes.get(start)? as char;
    let size: usize = std::str::from_utf8(bytes.get(start + 1..)?)
        .ok()?
        .parse()
        .ok()?;
    let dtype = match (kind, size) {
        ('b', 1) | ('?', 1) => ScalarType::Bool,
        ('i', 1) => ScalarType::I8,
        ('i', 2) => ScalarType::I16,
        ('i', 4) => ScalarType::I32,
        ('i', 8) => ScalarType::I64,
        ('u', 1) => ScalarType::U8,
        ('u', 2) => ScalarType::U16,
        ('u', 4) => ScalarType::U32,
        ('u', 8) => ScalarType::U64,
        ('f', 2) => ScalarType::F16,
        ('f', 4) => ScalarType::F32,
        ('f', 8) => ScalarType::F64,
        _ => return None,
    };
    Some((dtype, endian))
}

pub fn safetensors_scalar_type(dtype: &str) -> Option<ScalarType> {
    match dtype {
        "F64" => Some(ScalarType::F64),
        "F32" => Some(ScalarType::F32),
        "F16" => Some(ScalarType::F16),
        "BF16" => Some(ScalarType::BF16),
        "I64" => Some(ScalarType::I64),
        "U64" => Some(ScalarType::U64),
        "I32" => Some(ScalarType::I32),
        "U32" => Some(ScalarType::U32),
        "I16" => Some(ScalarType::I16),
        "U16" => Some(ScalarType::U16),
        "I8" => Some(ScalarType::I8),
        "U8" => Some(ScalarType::U8),
        "BOOL" => Some(ScalarType::Bool),
        _ => None,
    }
}

/// Map PyTorch storage dtype labels emitted by the checkpoint parser to a
/// fixed-width scalar layout.
pub fn pytorch_scalar_type(dtype: &str) -> Option<ScalarType> {
    match dtype {
        "F64" => Some(ScalarType::F64),
        "F32" => Some(ScalarType::F32),
        "F16" => Some(ScalarType::F16),
        "BF16" => Some(ScalarType::BF16),
        "I64" => Some(ScalarType::I64),
        "I32" => Some(ScalarType::I32),
        "I16" => Some(ScalarType::I16),
        "I8" => Some(ScalarType::I8),
        "U8" => Some(ScalarType::U8),
        "BOOL" => Some(ScalarType::Bool),
        _ => None,
    }
}

pub fn onnx_scalar_type(data_type: i64) -> Option<ScalarType> {
    match data_type {
        1 => Some(ScalarType::F32),
        2 => Some(ScalarType::U8),
        3 => Some(ScalarType::I8),
        4 => Some(ScalarType::U16),
        5 => Some(ScalarType::I16),
        6 => Some(ScalarType::I32),
        7 => Some(ScalarType::I64),
        9 => Some(ScalarType::Bool),
        10 => Some(ScalarType::F16),
        11 => Some(ScalarType::F64),
        12 => Some(ScalarType::U32),
        13 => Some(ScalarType::U64),
        16 => Some(ScalarType::BF16),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RawComparison {
    pub elements: u64,
    pub compared_elements: u64,
    pub sampled: bool,
    pub changed_values: u64,
    pub max_abs_delta: f64,
    pub mean_abs_delta: f64,
    pub relative_l2: Option<f64>,
    pub cosine_similarity: Option<f64>,
}

/// Accumulates pairwise delta metrics for two aligned numeric sequences.
#[derive(Debug, Default)]
pub struct DeltaAccumulator {
    compared: u64,
    changed: u64,
    max_abs: f64,
    sum_abs: f64,
    sum_left_sq: f64,
    sum_right_sq: f64,
    sum_delta_sq: f64,
    dot: f64,
}

impl DeltaAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, left_value: f64, right_value: f64) {
        self.compared = self.compared.saturating_add(1);
        let equal = left_value == right_value
            || (left_value.is_nan() && right_value.is_nan())
            || (left_value == 0.0 && right_value == 0.0);
        if !equal {
            self.changed = self.changed.saturating_add(1);
            let delta = (left_value - right_value).abs();
            if delta.is_finite() {
                self.max_abs = self.max_abs.max(delta);
                self.sum_abs += delta;
            }
        }
        if left_value.is_finite() && right_value.is_finite() {
            let delta = left_value - right_value;
            self.sum_delta_sq += delta * delta;
            self.sum_left_sq += left_value * left_value;
            self.sum_right_sq += right_value * right_value;
            self.dot += left_value * right_value;
        }
    }

    pub fn finish(self, elements: u64, sampled: bool) -> RawComparison {
        let mean_abs = if self.compared == 0 {
            0.0
        } else {
            self.sum_abs / self.compared as f64
        };
        let left_norm = self.sum_left_sq.sqrt();
        let right_norm = self.sum_right_sq.sqrt();
        let denominator = left_norm.max(right_norm);
        let relative_l2 = if denominator > 0.0 && denominator.is_finite() {
            let value = self.sum_delta_sq.sqrt() / denominator;
            value.is_finite().then_some(value)
        } else {
            None
        };
        let cosine_similarity = if left_norm > 0.0 && right_norm > 0.0 {
            let value = (self.dot / (left_norm * right_norm)).clamp(-1.0, 1.0);
            value.is_finite().then_some(value)
        } else {
            None
        };
        RawComparison {
            elements,
            compared_elements: self.compared,
            sampled,
            changed_values: self.changed,
            max_abs_delta: if self.max_abs.is_finite() {
                self.max_abs
            } else {
                0.0
            },
            mean_abs_delta: if mean_abs.is_finite() { mean_abs } else { 0.0 },
            relative_l2,
            cosine_similarity,
        }
    }
}

/// Compare two aligned numeric sequences element-by-element using the same
/// deterministic sampling and NaN semantics as [`compare_raw`]. The
/// `pair_at` callback is only invoked for sampled indices.
pub(crate) fn compare_indexed(
    total: u64,
    mut pair_at: impl FnMut(u64) -> Option<(f64, f64)>,
) -> Option<RawComparison> {
    let stride = sampling_stride(total);
    let sampled = stride > 1;
    let mut accumulator = DeltaAccumulator::new();
    let mut index = 0u64;
    while index < total {
        let (left_value, right_value) = pair_at(index)?;
        accumulator.push(left_value, right_value);
        index = index.saturating_add(stride);
    }
    Some(accumulator.finish(total, sampled))
}

/// Compare two raw tensor payloads of the same scalar layout. Returns `None`
/// when the byte lengths are unequal or not aligned to the scalar width.
pub fn compare_raw(
    left: &[u8],
    right: &[u8],
    dtype: ScalarType,
    left_endian: Endian,
    right_endian: Endian,
) -> Option<RawComparison> {
    let width = dtype.bytes();
    if left.len() != right.len() || !left.len().is_multiple_of(width) {
        return None;
    }
    let total = (left.len() / width) as u64;
    compare_indexed(total, |index| {
        let offset = usize::try_from(index.checked_mul(width as u64)?).ok()?;
        let left_slice = left.get(offset..offset + width)?;
        let right_slice = right.get(offset..offset + width)?;
        Some((
            decode_scalar(left_slice, dtype, left_endian),
            decode_scalar(right_slice, dtype, right_endian),
        ))
    })
}

pub fn gguf_scalar_type(tensor_type: u32) -> Option<ScalarType> {
    match tensor_type {
        0 => Some(ScalarType::F32),
        1 => Some(ScalarType::F16),
        24 => Some(ScalarType::I8),
        25 => Some(ScalarType::I16),
        26 => Some(ScalarType::I32),
        27 => Some(ScalarType::I64),
        28 => Some(ScalarType::F64),
        30 => Some(ScalarType::BF16),
        _ => None,
    }
}

/// Product of tensor dimensions, or `None` on invalid or overflowing dims.
pub fn element_count(dims: &[u64]) -> Option<u64> {
    let mut count: u64 = 1;
    for dim in dims {
        count = count.checked_mul(*dim)?;
    }
    Some(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f32_bytes(values: &[f32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    #[test]
    fn summarizes_float_statistics_and_special_values() {
        let bytes = f32_bytes(&[-2.0, 0.0, 4.0, f32::NAN, f32::INFINITY]);
        let stats = summarize_raw(&bytes, ScalarType::F32, Endian::Little).unwrap();
        assert_eq!(stats["elements"], 5);
        assert_eq!(stats["finite_count"], 3);
        assert_eq!(stats["nan_count"], 1);
        assert_eq!(stats["pos_inf_count"], 1);
        assert_eq!(stats["zero_count"], 1);
        assert_eq!(stats["min"], -2.0);
        assert_eq!(stats["max"], 4.0);
        assert_eq!(stats["abs_max"], 4.0);
        assert!((stats["mean"].as_f64().unwrap() - 2.0 / 3.0).abs() < 1e-12);
        assert!(stats.get("sampled").is_none());
    }

    #[test]
    fn summarizes_integer_and_big_endian_values() {
        let bytes: Vec<u8> = [1i16, -3, 7]
            .iter()
            .flat_map(|value| value.to_be_bytes())
            .collect();
        let stats = summarize_raw(&bytes, ScalarType::I16, Endian::Big).unwrap();
        assert_eq!(stats["min"], -3.0);
        assert_eq!(stats["max"], 7.0);
        assert!((stats["mean_abs"].as_f64().unwrap() - 11.0 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn marks_sampled_summaries_and_delta_metrics() {
        let mut stats = StatsAccumulator::new();
        stats.push(1.0);
        stats.push(3.0);
        let value = stats.finish(1_000_000, true);
        assert_eq!(value["elements"], 1_000_000);
        assert_eq!(value["sampled"], true);
        assert_eq!(value["sampled_elements"], 2);
        assert_eq!(value["mean"], 2.0);

        let mut deltas = DeltaAccumulator::new();
        deltas.push(1.0, 1.0);
        deltas.push(f64::NAN, f64::NAN);
        deltas.push(2.0, 3.0);
        let comparison = deltas.finish(100, true);
        assert_eq!(comparison.elements, 100);
        assert_eq!(comparison.compared_elements, 3);
        assert!(comparison.sampled);
        assert_eq!(comparison.changed_values, 1);
        assert_eq!(comparison.max_abs_delta, 1.0);
        assert!((comparison.mean_abs_delta - 1.0 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn indexed_helpers_sample_and_handle_nan_pairs() {
        let values = [1.0_f64, 2.0, 3.0];
        let stats = summarize_indexed(3, |index| values.get(index as usize).copied())
            .expect("indexed summary");
        assert_eq!(stats["elements"], 3);
        assert_eq!(stats["mean"], 2.0);

        let comparison = compare_indexed(3, |index| {
            let left = values.get(index as usize).copied()?;
            let right = if index == 0 { f64::NAN } else { left };
            Some((left, right))
        })
        .expect("indexed comparison");
        assert_eq!(comparison.elements, 3);
        assert_eq!(comparison.compared_elements, 3);
        assert_eq!(comparison.changed_values, 1);

        let nan_pair = compare_indexed(1, |_| Some((f64::NAN, f64::NAN))).expect("nan comparison");
        assert_eq!(nan_pair.changed_values, 0);
    }

    #[test]
    fn detects_type_layouts_and_rejects_partial_elements() {
        assert_eq!(
            numpy_scalar_type("<f4"),
            Some((ScalarType::F32, Endian::Little))
        );
        assert_eq!(
            numpy_scalar_type(">i8"),
            Some((ScalarType::I64, Endian::Big))
        );
        assert!(numpy_scalar_type("|S4").is_none());
        assert!(summarize_raw(&[1, 2, 3], ScalarType::F16, Endian::Little).is_none());
    }
}
