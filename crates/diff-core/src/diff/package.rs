use crate::engine::ResourceBudget;
use flate2::{Decompress, FlushDecompress, Status};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::io::Read;
use std::sync::Arc;
use zip::ZipArchive;

/// One open ZIP package per input side. Office/OpenDocument parsing and media
/// hashing share it, so the central directory is scanned once instead of once
/// per part.
pub(crate) struct Package<'a> {
    archive: RefCell<ZipArchive<std::io::Cursor<&'a [u8]>>>,
    bytes: &'a [u8],
    pub(crate) names: Vec<String>,
    /// Reused 64 KiB output buffer for streaming decompression.
    scratch: RefCell<Vec<u8>>,
    /// Reused raw-deflate state so each entry does not allocate a fresh
    /// 32 KiB inflate window.
    inflater: RefCell<Decompress>,
    budget: Option<Arc<ResourceBudget>>,
    max_entry_bytes: u64,
}

#[derive(Clone, Copy)]
struct RawEntry {
    declared: u64,
    compressed_size: u64,
    data_start: u64,
    crc32: u32,
    compression: zip::CompressionMethod,
    encrypted: bool,
}

const DEFAULT_PACKAGE_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const DEFAULT_PACKAGE_EXPANDED_BYTES: u64 = 256 * 1024 * 1024;

fn has_aes_extra_field(mut extra: Option<&[u8]>) -> bool {
    while let Some(bytes) = extra {
        if bytes.len() < 4 {
            return false;
        }
        let id = u16::from_le_bytes([bytes[0], bytes[1]]);
        let size = usize::from(u16::from_le_bytes([bytes[2], bytes[3]]));
        let Some(rest) = bytes.get(4..) else {
            return false;
        };
        if rest.len() < size {
            return false;
        }
        if id == 0x9901 {
            return true;
        }
        extra = rest.get(size..);
    }
    false
}

impl<'a> Package<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> std::result::Result<Self, String> {
        // Fallback text extractors do not receive the engine's file limits.
        // Give them their own conservative per-entry and total bounds so a
        // crafted package cannot expand without limit.
        Self::with_limits(
            bytes,
            Some(Arc::new(ResourceBudget::new(
                DEFAULT_PACKAGE_EXPANDED_BYTES,
            ))),
            DEFAULT_PACKAGE_ENTRY_BYTES,
        )
    }

    pub(crate) fn with_limits(
        bytes: &'a [u8],
        budget: Option<Arc<ResourceBudget>>,
        max_entry_bytes: u64,
    ) -> std::result::Result<Self, String> {
        let mut archive =
            ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|error| error.to_string())?;
        let mut names = Vec::with_capacity(archive.len());
        for index in 0..archive.len() {
            // Only the names are needed here; the raw reader avoids setting up
            // a decompression buffer for every entry during package open.
            let (name, encrypted, compression) = {
                let entry = archive
                    .by_index_raw(index)
                    .map_err(|error| error.to_string())?;
                (
                    entry.name().to_string(),
                    entry.encrypted() || has_aes_extra_field(entry.extra_data()),
                    entry.compression(),
                )
            };
            // Preserve the full reader's open-time failures for encrypted or
            // unsupported entries without paying its per-entry allocation cost
            // for ordinary Stored/Deflated parts.
            let supported_compression = matches!(
                compression,
                zip::CompressionMethod::Stored
                    | zip::CompressionMethod::Deflated
                    | zip::CompressionMethod::Deflate64
                    | zip::CompressionMethod::Bzip2
                    | zip::CompressionMethod::Zstd
                    | zip::CompressionMethod::Lzma
            );
            if encrypted || !supported_compression {
                archive.by_index(index).map_err(|error| error.to_string())?;
            }
            names.push(name);
        }
        Ok(Self {
            archive: RefCell::new(archive),
            bytes,
            names,
            scratch: RefCell::new(vec![0; 64 * 1024]),
            inflater: RefCell::new(Decompress::new(false)),
            budget,
            max_entry_bytes,
        })
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.names.iter().any(|candidate| candidate == name)
    }

    fn raw_entry(&self, name: &str) -> Option<RawEntry> {
        let mut archive = self.archive.borrow_mut();
        let index = archive.index_for_name(name)?;
        let raw = archive.by_index_raw(index).ok()?;
        let encrypted = raw.encrypted() || has_aes_extra_field(raw.extra_data());
        Some(RawEntry {
            declared: raw.size(),
            compressed_size: raw.compressed_size(),
            data_start: raw.data_start(),
            crc32: raw.crc32(),
            compression: raw.compression(),
            encrypted,
        })
    }

    /// Decompresses a plain Stored/Deflated entry into `emit` using the
    /// package's reusable inflater. Returns `None` for anything unusual so the
    /// caller can fall back to the zip crate's full reader and error behavior.
    fn decode_fast(&self, meta: &RawEntry, mut emit: impl FnMut(&[u8]) -> bool) -> Option<()> {
        if meta.encrypted {
            return None;
        }
        let start = usize::try_from(meta.data_start).ok()?;
        let length = usize::try_from(meta.compressed_size).ok()?;
        let end = start.checked_add(length)?;
        let compressed = self.bytes.get(start..end)?;
        match meta.compression {
            zip::CompressionMethod::Stored => emit(compressed).then_some(()),
            zip::CompressionMethod::Deflated => {
                let mut inflater = self.inflater.borrow_mut();
                inflater.reset(false);
                let mut scratch = self.scratch.borrow_mut();
                let mut input_pos = 0usize;
                loop {
                    let before_in = inflater.total_in();
                    let before_out = inflater.total_out();
                    let status = inflater
                        .decompress(
                            &compressed[input_pos..],
                            &mut scratch[..],
                            FlushDecompress::None,
                        )
                        .ok()?;
                    let consumed = (inflater.total_in() - before_in) as usize;
                    let produced = (inflater.total_out() - before_out) as usize;
                    input_pos = input_pos.checked_add(consumed)?;
                    if produced > 0 && !emit(&scratch[..produced]) {
                        return None;
                    }
                    if status == Status::StreamEnd {
                        return Some(());
                    }
                    if consumed == 0 && produced == 0 {
                        return None;
                    }
                    if input_pos >= compressed.len() && produced == 0 {
                        return None;
                    }
                }
            }
            _ => None,
        }
    }

    pub(crate) fn read(&self, name: &str) -> std::result::Result<Vec<u8>, String> {
        self.read_internal(name, true)
    }

    fn read_internal(
        &self,
        name: &str,
        charge_budget: bool,
    ) -> std::result::Result<Vec<u8>, String> {
        let raw = self.raw_entry(name);
        let declared = if let Some(meta) = raw {
            meta.declared
        } else {
            let mut archive = self.archive.borrow_mut();
            let entry = archive.by_name(name).map_err(|error| error.to_string())?;
            entry.size()
        };
        if declared > self.max_entry_bytes {
            return Err(format!(
                "{name}: archive entry exceeds the detailed-diff limit"
            ));
        }
        // Reserve before decompressing. Prefer one byte beyond the declared
        // size so a lying header is detected; if the entry exactly fits the
        // remaining budget, reserve the declared size itself so a legitimate
        // exact fit still succeeds. Neither path reads past its reservation.
        let probe_limit = declared
            .checked_add(1)
            .ok_or_else(|| format!("{name}: archive entry is too large"))?;
        let (mut reservation, limit) = if charge_budget {
            match &self.budget {
                Some(budget) => match budget.reserve(probe_limit) {
                    Some(reservation) => (Some(reservation), probe_limit),
                    None => match budget.reserve(declared) {
                        Some(reservation) => (Some(reservation), declared),
                        None => {
                            return Err(
                                "expanded-bytes budget exhausted while reading document parts"
                                    .into(),
                            );
                        }
                    },
                },
                None => (None, probe_limit),
            }
        } else {
            (None, probe_limit)
        };
        let capacity =
            usize::try_from(limit).map_err(|_| format!("{name}: archive entry is too large"))?;
        let mut data = Vec::new();
        data.try_reserve_exact(capacity)
            .map_err(|error| format!("{name}: failed to reserve archive entry: {error}"))?;
        let mut size = 0u64;
        if let Some(meta) = raw.as_ref() {
            let mut crc = flate2::Crc::new();
            let decoded = self.decode_fast(meta, |chunk| {
                let next = size.saturating_add(chunk.len() as u64);
                if next > limit {
                    return false;
                }
                data.extend_from_slice(chunk);
                crc.update(chunk);
                size = next;
                true
            });
            if decoded.is_some() && size == declared && crc.sum() == meta.crc32 {
                if let Some(reservation) = reservation.as_mut()
                    && !reservation.record(size)
                {
                    return Err(
                        "expanded-bytes budget exhausted while reading document parts".into(),
                    );
                }
                return Ok(data);
            }
            data.clear();
            size = 0;
        }
        let mut archive = self.archive.borrow_mut();
        let mut entry = archive.by_name(name).map_err(|error| error.to_string())?;
        let mut scratch = self.scratch.borrow_mut();
        let mut limited = (&mut entry).take(limit);
        loop {
            let remaining = limit.saturating_sub(size);
            if remaining == 0 {
                break;
            }
            let take = remaining.min(scratch.len() as u64) as usize;
            let read = limited
                .read(&mut scratch[..take])
                .map_err(|error| error.to_string())?;
            if read == 0 {
                break;
            }
            data.extend_from_slice(&scratch[..read]);
            size += read as u64;
            // The declared size is untrusted; a larger stream must not
            // silently truncate or consume budget beyond the reservation.
            if size > declared {
                return Err(format!("{name}: archive entry exceeds its declared size"));
            }
        }
        if limit == declared {
            // The probe byte could not be reserved because the entry exactly
            // fit the remaining budget. Read one byte into a fixed buffer so
            // a lying declared size is still detected without allocating past
            // the reservation.
            let mut extra = [0u8; 1];
            let read = entry.read(&mut extra).map_err(|error| error.to_string())?;
            if read != 0 {
                return Err(format!("{name}: archive entry exceeds its declared size"));
            }
        }
        if let Some(reservation) = reservation.as_mut()
            && !reservation.record(size)
        {
            return Err("expanded-bytes budget exhausted while reading document parts".into());
        }
        Ok(data)
    }

    pub(crate) fn read_text(&self, name: &str) -> std::result::Result<String, String> {
        let data = self.read(name)?;
        String::from_utf8(data).map_err(|error| error.to_string())
    }

    /// Read a package part after its size was already charged to the shared
    /// budget (XLSX metadata / shared-strings precharge), without charging the
    /// expanded-bytes budget a second time.
    pub(crate) fn read_text_unbudgeted(&self, name: &str) -> std::result::Result<String, String> {
        let data = self.read_internal(name, false)?;
        String::from_utf8(data).map_err(|error| error.to_string())
    }

    /// Charge an entry's declared uncompressed size without reading it. Used
    /// for parts that are handed to a third-party parser (XLSX shared strings)
    /// so the comparison budget still sees them before that parser allocates.
    pub(crate) fn charge_declared_entry(&self, name: &str) -> std::result::Result<bool, String> {
        let size = if let Some(meta) = self.raw_entry(name) {
            meta.declared
        } else {
            let mut archive = self.archive.borrow_mut();
            let entry = archive.by_name(name).map_err(|error| error.to_string())?;
            entry.size()
        };
        if size > self.max_entry_bytes {
            return Err(format!(
                "{name}: archive entry exceeds the detailed-diff limit"
            ));
        }
        match &self.budget {
            Some(budget) => Ok(budget.charge(size)),
            None => Ok(true),
        }
    }

    /// Hash one entry without materialising it. The same 64 KiB buffer is
    /// reused for every entry and every comparison side that owns a package.
    pub(crate) fn hash_entry(
        &self,
        name: &str,
    ) -> std::result::Result<Option<(String, u64)>, String> {
        let raw = self.raw_entry(name);
        let declared = if let Some(meta) = raw {
            meta.declared
        } else {
            let mut archive = self.archive.borrow_mut();
            let entry = match archive.by_name(name) {
                Ok(entry) => entry,
                Err(_) => return Ok(None),
            };
            entry.size()
        };
        if declared > self.max_entry_bytes {
            return Err(format!(
                "{name}: archive entry exceeds the detailed-diff limit"
            ));
        }
        // Reserve before touching the decompressor. The extra byte detects an
        // entry whose stream is larger than its declared size; a legitimate
        // entry that exactly exhausts the remaining budget falls back to a
        // reservation of the declared size.
        let probe_limit = declared
            .checked_add(1)
            .ok_or_else(|| format!("{name}: archive entry is too large"))?;
        let (mut reservation, limit) = match &self.budget {
            Some(budget) => match budget.reserve(probe_limit) {
                Some(reservation) => (Some(reservation), probe_limit),
                None => match budget.reserve(declared) {
                    Some(reservation) => (Some(reservation), declared),
                    None => {
                        return Err(
                            "expanded-bytes budget exhausted while hashing document media".into(),
                        );
                    }
                },
            },
            None => (None, probe_limit),
        };
        let finish_hash = |digest: [u8; 32]| -> String {
            let mut hash = String::with_capacity(digest.len() * 2);
            for byte in digest {
                use std::fmt::Write as _;
                let _ = write!(hash, "{byte:02x}");
            }
            hash
        };
        if let Some(meta) = raw.as_ref() {
            let mut hasher = Sha256::new();
            let mut crc = flate2::Crc::new();
            let mut size = 0u64;
            let decoded = self.decode_fast(meta, |chunk| {
                let next = size.saturating_add(chunk.len() as u64);
                if next > limit {
                    return false;
                }
                hasher.update(chunk);
                crc.update(chunk);
                size = next;
                true
            });
            if decoded.is_some() && size == declared && crc.sum() == meta.crc32 {
                if let Some(reservation) = reservation.as_mut()
                    && !reservation.record(size)
                {
                    return Err(
                        "expanded-bytes budget exhausted while hashing document media".into(),
                    );
                }
                return Ok(Some((finish_hash(hasher.finalize().into()), size)));
            }
        }
        let mut archive = self.archive.borrow_mut();
        let mut entry = match archive.by_name(name) {
            Ok(entry) => entry,
            Err(_) => return Ok(None),
        };
        let mut scratch = self.scratch.borrow_mut();
        let mut hasher = Sha256::new();
        let mut size = 0u64;
        loop {
            let remaining = limit.saturating_sub(size);
            if remaining == 0 {
                break;
            }
            let take = remaining.min(scratch.len() as u64) as usize;
            let read = entry
                .read(&mut scratch[..take])
                .map_err(|error| error.to_string())?;
            if read == 0 {
                break;
            }
            hasher.update(&scratch[..read]);
            size += read as u64;
            if size > declared {
                return Err(format!("{name}: archive entry exceeds its declared size"));
            }
        }
        if limit == declared {
            let mut extra = [0u8; 1];
            let read = entry.read(&mut extra).map_err(|error| error.to_string())?;
            if read != 0 {
                return Err(format!("{name}: archive entry exceeds its declared size"));
            }
        }
        if let Some(reservation) = reservation.as_mut()
            && !reservation.record(size)
        {
            return Err("expanded-bytes budget exhausted while hashing document media".into());
        }
        Ok(Some((finish_hash(hasher.finalize().into()), size)))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/package.rs"]
mod tests;
