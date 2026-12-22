//! Bounded LZMA-Alone and Snappy framed decompression helpers.
//!
//! Both decoders stream into bounded buffers so malformed or oversized input
//! cannot force unbounded output allocation. Limits are compared using
//! saturating arithmetic so callers may pass values near `u64::MAX`.

use crate::engine::ResourceBudget;
use std::io::{Read, Write};

const LZMA_HEADER_BYTES: usize = 13;
const LZMA_PROPERTIES_LIMIT: u8 = 225;
const SNAPPY_STREAM_MAGIC: &[u8; 10] = b"\xff\x06\x00\x00sNaPpY";
const READ_CHUNK_BYTES: usize = 16 * 1024;

/// Decompress an LZMA-Alone stream, rejecting output larger than `limit`.
pub fn decompress_lzma(bytes: &[u8], limit: u64) -> Result<Vec<u8>, String> {
    decompress_lzma_inner(bytes, limit, None)
}

/// Like [`decompress_lzma`], but charges each produced chunk against the
/// shared expanded-bytes budget before growing the output buffer.
pub fn decompress_lzma_with_budget(
    bytes: &[u8],
    limit: u64,
    budget: &ResourceBudget,
) -> Result<Vec<u8>, String> {
    decompress_lzma_inner(bytes, limit, Some(budget))
}

fn decompress_lzma_inner(
    bytes: &[u8],
    limit: u64,
    budget: Option<&ResourceBudget>,
) -> Result<Vec<u8>, String> {
    if bytes.is_empty() {
        return Err("LZMA input is empty".to_string());
    }
    if bytes.len() < LZMA_HEADER_BYTES {
        return Err("truncated LZMA header".to_string());
    }
    let properties = bytes[0];
    if properties >= LZMA_PROPERTIES_LIMIT {
        return Err(format!("invalid LZMA properties byte {properties}"));
    }
    // LZMA-Alone header: 1 byte properties, 4 bytes dictionary size, then the
    // 8-byte uncompressed size. An all-ones size means "unknown, use the end
    // marker". Rejecting an already-oversized declared size avoids doing any
    // decoding work for a stream that cannot fit within the caller's limit.
    let declared_size = u64::from_le_bytes(
        bytes[5..13]
            .try_into()
            .map_err(|_| "truncated LZMA header".to_string())?,
    );
    if declared_size != u64::MAX && declared_size > limit {
        return Err(format!(
            "LZMA output size {declared_size} exceeds the limit of {limit} bytes"
        ));
    }
    // lzma-rs buffers decoded bytes in a dictionary-sized window before
    // flushing to the writer. Bounding its internal buffer by the same limit
    // prevents a huge declared dictionary from buffering past the limit.
    let options = lzma_rs::decompress::Options {
        memlimit: Some(usize::try_from(limit).unwrap_or(usize::MAX)),
        ..Default::default()
    };
    let mut input = bytes;
    let mut output = LimitedBuffer::new_budgeted(limit, budget);
    lzma_rs::lzma_decompress_with_options(&mut input, &mut output, &options)
        .map_err(|error| format!("invalid LZMA stream: {error}"))?;
    Ok(output.into_inner())
}

/// Decompress a Snappy framed stream, rejecting output larger than `limit`.
pub fn decompress_snappy_framed(bytes: &[u8], limit: u64) -> Result<Vec<u8>, String> {
    decompress_snappy_framed_inner(bytes, limit, None)
}

/// Like [`decompress_snappy_framed`], but charges each produced chunk against
/// the shared expanded-bytes budget before growing the output buffer.
pub fn decompress_snappy_framed_with_budget(
    bytes: &[u8],
    limit: u64,
    budget: &ResourceBudget,
) -> Result<Vec<u8>, String> {
    decompress_snappy_framed_inner(bytes, limit, Some(budget))
}

fn decompress_snappy_framed_inner(
    bytes: &[u8],
    limit: u64,
    budget: Option<&ResourceBudget>,
) -> Result<Vec<u8>, String> {
    if bytes.is_empty() {
        return Err("Snappy framed input is empty".to_string());
    }
    if !bytes.starts_with(SNAPPY_STREAM_MAGIC) {
        return Err("missing Snappy framed stream identifier".to_string());
    }
    let ceiling = limit.saturating_add(1);
    let mut decoder = snap::read::FrameDecoder::new(bytes);
    let mut output = LimitedBuffer::new_budgeted(limit, budget);
    let mut chunk = [0u8; READ_CHUNK_BYTES];
    loop {
        let current = output.len() as u64;
        let remaining = ceiling.saturating_sub(current);
        if remaining == 0 {
            break;
        }
        let want = remaining.min(chunk.len() as u64) as usize;
        let read = decoder
            .read(&mut chunk[..want])
            .map_err(|error| format!("invalid Snappy framed stream: {error}"))?;
        if read == 0 {
            break;
        }
        output
            .write_all(&chunk[..read])
            .map_err(|error| format!("Snappy framed output limit: {error}"))?;
    }
    if output.len() as u64 > limit {
        return Err(format!(
            "Snappy framed output exceeds the limit of {limit} bytes"
        ));
    }
    Ok(output.into_inner())
}

struct LimitedBuffer<'a> {
    data: Vec<u8>,
    limit: u64,
    budget: Option<&'a ResourceBudget>,
}

impl<'a> LimitedBuffer<'a> {
    fn new_budgeted(limit: u64, budget: Option<&'a ResourceBudget>) -> Self {
        let capacity = limit.min(64 * 1024) as usize;
        Self {
            data: Vec::with_capacity(capacity),
            limit,
            budget,
        }
    }

    fn len(&self) -> usize {
        self.data.len()
    }

    fn into_inner(self) -> Vec<u8> {
        self.data
    }
}

impl Write for LimitedBuffer<'_> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let next = (self.data.len() as u64).checked_add(buffer.len() as u64);
        if next.is_none_or(|next| next > self.limit) {
            return Err(std::io::Error::other(format!(
                "output exceeds the limit of {} bytes",
                self.limit
            )));
        }
        if let Some(budget) = self.budget
            && !budget.charge(buffer.len() as u64)
        {
            return Err(std::io::Error::other(
                "expanded-bytes budget exhausted while decompressing",
            ));
        }
        self.data.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/compression_extra.rs"]
mod tests;
