use crate::detect::{detect_bytes, detect_file, detect_header_bytes, extension_kind};
use crate::diff::{
    arsc, binary, documents, documents_extra, executable, font, image as image_diff, mapping,
    sqlite, structured, table, text, tokens, tree_diff, workbook,
};
use crate::error::{DiffError, Result};
use crate::model::*;
use crate::progress::{EntryProgress, ProgressHandle};
use crate::text_stream;
use globset::{Glob, GlobSet, GlobSetBuilder};
use quick_xml::XmlVersion;
use quick_xml::events::Event;
use rayon::prelude::*;
use sha2::{Digest, Sha256, Sha512};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;
use zip::ZipArchive;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffMode {
    #[default]
    Text,
    Token,
    Tree,
    Graph,
}

/// Hash-only comparison algorithm.
///
/// `Sha128` is the first 128 bits (first 16 bytes) of the SHA-256 digest,
/// rendered as 32 lowercase hex characters. It is not a distinct standardized
/// hash function, but a deterministic truncated SHA-256 output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HashAlgorithm {
    Sha128,
    Sha256,
}

impl HashAlgorithm {
    pub fn label(self) -> &'static str {
        match self {
            Self::Sha128 => "sha128",
            Self::Sha256 => "sha256",
        }
    }

    pub fn bits(self) -> u32 {
        match self {
            Self::Sha128 => 128,
            Self::Sha256 => 256,
        }
    }

    fn digest_bytes(self) -> usize {
        match self {
            Self::Sha128 => 16,
            Self::Sha256 => 32,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DecompileOptions {
    #[serde(default)]
    pub objdump: Option<PathBuf>,
    #[serde(default = "default_decompile_max_lines")]
    pub max_lines: usize,
    /// Native code disassembly is authorized separately from the embedded
    /// DEX-to-Java path, which headless APK runs may use on their own.
    #[serde(default = "default_true")]
    pub allow_native: bool,
    /// Embedded DEX-to-Java comparison. Kept separate from `allow_native` so
    /// `--no-native-disasm` can keep DEX semantic comparison (and
    /// `--no-dex-decompile` can still disassemble native libraries).
    #[serde(default = "default_true")]
    pub allow_dex: bool,
    /// Show generated DEX classes (`R$*`, synthetic classes) in full instead of
    /// folding them into a compact summary.
    #[serde(default)]
    pub include_dex_generated: bool,
    /// Exclude generated DEX classes from the comparison entirely.
    #[serde(default)]
    pub ignore_dex_generated: bool,
}

fn default_true() -> bool {
    true
}

fn default_decompile_max_lines() -> usize {
    20_000
}

impl Default for DecompileOptions {
    fn default() -> Self {
        Self {
            objdump: None,
            max_lines: default_decompile_max_lines(),
            allow_native: true,
            allow_dex: true,
            include_dex_generated: false,
            ignore_dex_generated: false,
        }
    }
}

/// Sentinel used when the caller explicitly disables the per-file size limit.
/// It stays well below `u64::MAX` so internal `limit + 1` reads cannot overflow.
pub const UNLIMITED_FILE_BYTES: u64 = u64::MAX / 2;

/// Default budget for the total amount of unpacked data (archive entries and
/// decompressed streams, both sides, every nesting level) one comparison may
/// produce. Per-entry limits bound one payload; this bounds their sum.
pub const DEFAULT_MAX_EXPANDED_BYTES: u64 = 1024 * 1024 * 1024;

/// Default budget for the bytes of file contents the parallel workers of one
/// comparison may hold in flight at the same time.
pub const DEFAULT_MAX_INFLIGHT_BYTES: u64 = 256 * 1024 * 1024;

/// Bounds the bytes of file contents the workers of one comparison may hold in
/// flight at the same time. Each task acquires its footprint (left + right
/// file size) before its contents are read and releases it when the node is
/// built, so the parallel work set stays bounded regardless of `jobs`: more
/// workers means more small tasks in flight, never more bytes.
///
/// A task whose footprint alone exceeds the budget is clamped to it, so it
/// always runs instead of deadlocking. `max_bytes == 0` disables the gate.
#[derive(Debug)]
struct InflightGate {
    max_bytes: u64,
    used: AtomicU64,
    waiters: AtomicUsize,
    wait_lock: Mutex<()>,
    available: std::sync::Condvar,
}

/// Lock a mutex without propagating poison from an isolated worker panic.
/// Comparison state is written in small critical sections; if a guarded panic
/// unwound while a lock was held, the next worker should continue from the
/// remaining valid state instead of aborting the whole report.
fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl InflightGate {
    fn new(max_bytes: u64) -> Self {
        Self {
            max_bytes,
            used: AtomicU64::new(0),
            waiters: AtomicUsize::new(0),
            wait_lock: Mutex::new(()),
            available: std::sync::Condvar::new(),
        }
    }

    fn acquire(&self, bytes: u64) -> InflightPermit<'_> {
        let footprint = if self.max_bytes == 0 {
            0
        } else {
            bytes.min(self.max_bytes)
        };
        if footprint == 0 {
            return InflightPermit {
                gate: self,
                footprint: 0,
            };
        }
        loop {
            let used = self.used.load(Ordering::Relaxed);
            // `footprint <= max_bytes`, so subtraction avoids overflowing when
            // callers configure a limit close to `u64::MAX`.
            if footprint <= self.max_bytes.saturating_sub(used)
                && self
                    .used
                    .compare_exchange_weak(
                        used,
                        used + footprint,
                        Ordering::AcqRel,
                        Ordering::Relaxed,
                    )
                    .is_ok()
            {
                return InflightPermit {
                    gate: self,
                    footprint,
                };
            }
            let mut wait = lock_unpoisoned(&self.wait_lock);
            // The slow path and release form a Dekker-style handshake on two
            // atomics (`used` and `waiters`). SeqCst ordering prevents a
            // waiter from publishing itself and then reading a stale `used`
            // value after release observed zero waiters (which would lose the
            // wakeup on weakly ordered CPUs).
            self.waiters.fetch_add(1, Ordering::SeqCst);
            loop {
                let used = self.used.load(Ordering::SeqCst);
                if footprint <= self.max_bytes.saturating_sub(used) {
                    self.waiters.fetch_sub(1, Ordering::SeqCst);
                    break;
                }
                wait = self
                    .available
                    .wait(wait)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
    }

    fn release(&self, footprint: u64) {
        if footprint == 0 {
            return;
        }
        self.used.fetch_sub(footprint, Ordering::SeqCst);
        if self.waiters.load(Ordering::SeqCst) > 0 {
            let _wait = lock_unpoisoned(&self.wait_lock);
            self.available.notify_all();
        }
    }
}

/// Held while a task's file contents are in memory; releases the footprint on
/// drop, waking the workers that are waiting for room.
struct InflightPermit<'a> {
    gate: &'a InflightGate,
    footprint: u64,
}

impl Drop for InflightPermit<'_> {
    fn drop(&mut self) {
        self.gate.release(self.footprint);
    }
}

#[derive(Debug, Clone, Copy)]
struct ZipEntryMeta {
    index: usize,
    size: u64,
    compressed_size: u64,
    data_start: u64,
    crc32: u32,
    compression: zip::CompressionMethod,
    encrypted: bool,
    is_lzma: bool,
    is_comment: bool,
}

#[derive(Debug, Clone)]
struct EntryStamp {
    hash: String,
    size: u64,
    kind: FileKind,
}

enum ZipReader<'a> {
    Memory(std::io::Cursor<&'a [u8]>),
    File(fs::File),
}

impl Read for ZipReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Memory(reader) => reader.read(buffer),
            Self::File(file) => file.read(buffer),
        }
    }
}

impl Seek for ZipReader<'_> {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        match self {
            Self::Memory(reader) => reader.seek(position),
            Self::File(file) => file.seek(position),
        }
    }
}

fn read_exact_at(file: &fs::File, mut offset: u64, mut buffer: &mut [u8]) -> std::io::Result<()> {
    if buffer.is_empty() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        while !buffer.is_empty() {
            let read = file.seek_read(buffer, offset)?;
            if read == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "short archive read",
                ));
            }
            offset += read as u64;
            buffer = &mut buffer[read..];
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        while !buffer.is_empty() {
            let read = file.read_at(buffer, offset)?;
            if read == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "short archive read",
                ));
            }
            offset += read as u64;
            buffer = &mut buffer[read..];
        }
        Ok(())
    }
    #[cfg(not(any(windows, unix)))]
    {
        let mut cloned = file.try_clone()?;
        cloned.seek(SeekFrom::Start(offset))?;
        cloned.read_exact(buffer)
    }
}

struct ZipFileSource {
    file: fs::File,
}

impl ZipFileSource {
    fn read_range(&self, offset: u64, length: u64) -> Option<Vec<u8>> {
        let length = usize::try_from(length).ok()?;
        let mut data = vec![0u8; length];
        read_exact_at(&self.file, offset, &mut data).ok()?;
        Some(data)
    }
}

enum ZipRawSource<'a> {
    Memory(&'a [u8]),
    File(ZipFileSource),
}

/// Streaming ZIP reader used by the archive comparison. The central directory
/// is scanned once, but entry payloads are decompressed on demand and dropped
/// immediately after use instead of keeping both sides' contents resident.
/// Large top-level ZIP/APK/JAR files use a file-backed reader so the archive
/// itself is never materialized in memory.
struct ZipStream<'a> {
    source: ZipRawSource<'a>,
    archive: Mutex<ZipArchive<ZipReader<'a>>>,
    entries: BTreeMap<String, ZipEntryMeta>,
    comment: Vec<u8>,
    charged: Mutex<BTreeSet<String>>,
    stamps: Mutex<BTreeMap<String, EntryStamp>>,
    stopped: AtomicBool,
    max_file_bytes: u64,
    label: String,
}

const ZIP_COMMENT_ENTRY: &str = ".__diff_everything_zip_comment__";

type LoadedStreamEntry = (usize, String, String, Option<Vec<u8>>, Option<Vec<u8>>);
type LoadedStreamEntryWithCtx = (usize, String, String, Option<Vec<u8>>, Option<Vec<u8>>, Ctx);
type LoadedStreamBatch = (usize, String, String, Vec<u8>, Vec<u8>);

trait StreamEntries {
    fn names(&self) -> Vec<&str>;
    fn contains(&self, name: &str) -> bool;
    fn size(&self, name: &str) -> Option<u64>;
    fn read(&self, name: &str, ctx: &mut Ctx) -> Result<Option<Vec<u8>>>;
    fn read_with_progress(
        &self,
        name: &str,
        ctx: &mut Ctx,
        progress: Option<&ProgressHandle>,
    ) -> Result<Option<Vec<u8>>> {
        let data = self.read(name, ctx)?;
        if let (Some(progress), Some(data)) = (progress, &data) {
            progress.add_entry_bytes(data.len() as u64);
        }
        Ok(data)
    }
    fn stamp(&self, name: &str, ctx: &mut Ctx) -> Result<Option<EntryStamp>>;
    /// Some(true): entries are provably identical without decompressing.
    /// Some(false): compressed representation differs, so defer to a full
    /// comparison. None: no shortcut (or already stopped).
    fn equal_without_materializing(
        &self,
        _key: &str,
        _other: &Self,
        _other_key: &str,
    ) -> Option<bool>
    where
        Self: Sized,
    {
        None
    }
    fn stopped(&self) -> bool {
        false
    }
    /// Whether this entry can be decoded without the shared archive mutex,
    /// allowing a batch of entries to be decompressed in parallel.
    fn supports_parallel_read(&self, _name: &str) -> bool {
        false
    }
}

impl StreamEntries for ZipStream<'_> {
    fn names(&self) -> Vec<&str> {
        self.entries.keys().map(String::as_str).collect()
    }

    fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    fn size(&self, name: &str) -> Option<u64> {
        self.entries.get(name).map(|meta| meta.size)
    }

    fn read(&self, name: &str, ctx: &mut Ctx) -> Result<Option<Vec<u8>>> {
        ZipStream::read(self, name, ctx)
    }

    fn read_with_progress(
        &self,
        name: &str,
        ctx: &mut Ctx,
        progress: Option<&ProgressHandle>,
    ) -> Result<Option<Vec<u8>>> {
        ZipStream::read_with_progress(self, name, ctx, progress)
    }

    fn stamp(&self, name: &str, ctx: &mut Ctx) -> Result<Option<EntryStamp>> {
        ZipStream::stamp(self, name, ctx)
    }

    fn equal_without_materializing(
        &self,
        key: &str,
        other: &Self,
        other_key: &str,
    ) -> Option<bool> {
        if self.stopped() || other.stopped() {
            return None;
        }
        let left = self.entries.get(key)?;
        let right = other.entries.get(other_key)?;
        if left.is_comment
            || right.is_comment
            || left.encrypted
            || right.encrypted
            || left.size != right.size
        {
            return None;
        }
        if left.crc32 != right.crc32
            || left.compression != right.compression
            || left.compressed_size != right.compressed_size
        {
            return Some(false);
        }
        match (&self.source, &other.source) {
            (ZipRawSource::Memory(left_bytes), ZipRawSource::Memory(right_bytes)) => {
                let left_slice = self.raw_slice(left_bytes, left)?;
                let right_slice = other.raw_slice(right_bytes, right)?;
                Some(left_slice == right_slice)
            }
            (ZipRawSource::File(_), ZipRawSource::File(_)) => {
                self.raw_file_equal(left, other, right)
            }
            _ => None,
        }
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    fn supports_parallel_read(&self, name: &str) -> bool {
        self.entries.get(name).is_some_and(|meta| {
            !meta.is_comment
                && !meta.encrypted
                && !meta.is_lzma
                && matches!(
                    meta.compression,
                    zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
                )
        })
    }
}

impl ZipStream<'_> {
    fn raw_slice<'b>(&self, bytes: &'b [u8], meta: &ZipEntryMeta) -> Option<&'b [u8]> {
        let start = usize::try_from(meta.data_start).ok()?;
        let length = usize::try_from(meta.compressed_size).ok()?;
        let end = start.checked_add(length)?;
        bytes.get(start..end)
    }

    fn raw_file_equal(
        &self,
        left: &ZipEntryMeta,
        other: &Self,
        right: &ZipEntryMeta,
    ) -> Option<bool> {
        let (ZipRawSource::File(left_file), ZipRawSource::File(right_file)) =
            (&self.source, &other.source)
        else {
            return None;
        };
        let mut left_buffer = [0u8; 32 * 1024];
        let mut right_buffer = [0u8; 32 * 1024];
        let mut left_offset = left.data_start;
        let mut right_offset = right.data_start;
        let mut remaining = left.compressed_size;
        while remaining > 0 {
            let chunk = remaining.min(left_buffer.len() as u64) as usize;
            read_exact_at(&left_file.file, left_offset, &mut left_buffer[..chunk]).ok()?;
            read_exact_at(&right_file.file, right_offset, &mut right_buffer[..chunk]).ok()?;
            if left_buffer[..chunk] != right_buffer[..chunk] {
                return Some(false);
            }
            remaining -= chunk as u64;
            left_offset += chunk as u64;
            right_offset += chunk as u64;
        }
        Some(true)
    }

    fn decode_zip_deflate(&self, compressed: &[u8], meta: &ZipEntryMeta) -> Option<Vec<u8>> {
        if meta.size > self.max_file_bytes {
            return None;
        }
        let mut decoded = Vec::with_capacity(reserve_for_declared(meta.size));
        let mut decoder =
            flate2::read::DeflateDecoder::new(compressed).take(meta.size.saturating_add(1));
        decoder.read_to_end(&mut decoded).ok()?;
        if decoded.len() as u64 != meta.size {
            return None;
        }
        let mut crc = flate2::Crc::new();
        crc.update(&decoded);
        (crc.sum() == meta.crc32).then_some(decoded)
    }

    fn read_uncompressed_fast(&self, meta: &ZipEntryMeta) -> Option<Vec<u8>> {
        if meta.is_comment
            || meta.encrypted
            || meta.is_lzma
            || meta.size > self.max_file_bytes
            || meta.compressed_size > self.max_file_bytes
        {
            return None;
        }
        match meta.compression {
            zip::CompressionMethod::Stored => {
                if meta.compressed_size != meta.size {
                    return None;
                }
                let data = match &self.source {
                    ZipRawSource::Memory(bytes) => self.raw_slice(bytes, meta)?.to_vec(),
                    ZipRawSource::File(source) => {
                        source.read_range(meta.data_start, meta.compressed_size)?
                    }
                };
                if data.len() as u64 != meta.size {
                    return None;
                }
                let mut crc = flate2::Crc::new();
                crc.update(&data);
                (crc.sum() == meta.crc32).then_some(data)
            }
            zip::CompressionMethod::Deflated => match &self.source {
                ZipRawSource::Memory(bytes) => {
                    let compressed = self.raw_slice(bytes, meta)?;
                    self.decode_zip_deflate(compressed, meta)
                }
                ZipRawSource::File(source) => {
                    let compressed = source.read_range(meta.data_start, meta.compressed_size)?;
                    self.decode_zip_deflate(&compressed, meta)
                }
            },
            _ => None,
        }
    }

    fn read(&self, name: &str, ctx: &mut Ctx) -> Result<Option<Vec<u8>>> {
        self.read_with_progress(name, ctx, None)
    }

    fn read_with_progress(
        &self,
        name: &str,
        ctx: &mut Ctx,
        progress: Option<&ProgressHandle>,
    ) -> Result<Option<Vec<u8>>> {
        if self.stopped.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let Some(meta) = self.entries.get(name).copied() else {
            return Ok(None);
        };
        if !meta.is_comment && meta.size > self.max_file_bytes {
            ctx.warn(format!(
                "{}: archive entry {name} is larger than the detailed-diff limit",
                display_label(&self.label)
            ));
            ctx.omit();
            return Ok(None);
        }
        let already_charged = { lock_unpoisoned(&self.charged).contains(name) };
        let declared = if meta.is_comment {
            self.comment.len() as u64
        } else {
            meta.size
        };
        // Reserve the declared expanded size before allocating or starting the
        // decompressor. If the entry exceeds its declaration, the reservation
        // is released on error and the caller falls back safely.
        let budget = ctx.budget.clone();
        let mut reservation = if already_charged {
            None
        } else {
            let Some(reservation) = budget.reserve(declared) else {
                ctx.budget_exhausted(&self.label);
                self.stopped.store(true, Ordering::Relaxed);
                return Ok(None);
            };
            Some(reservation)
        };
        let data = if meta.is_comment {
            if self.comment.len() as u64 > self.max_file_bytes {
                ctx.warn(format!(
                    "{}: archive comment exceeds the detailed-diff limit",
                    display_label(&self.label)
                ));
                ctx.omit();
                return Ok(None);
            }
            if let Some(progress) = progress {
                progress.add_entry_bytes(self.comment.len() as u64);
            }
            self.comment.clone()
        } else if meta.is_lzma {
            if meta.compressed_size > self.max_file_bytes {
                ctx.warn(format!(
                    "{}: archive entry {name} has more compressed bytes than the detailed-diff limit",
                    display_label(&self.label)
                ));
                ctx.omit();
                return Ok(None);
            }
            let mut archive = lock_unpoisoned(&self.archive);
            let mut raw = archive
                .by_index_raw(meta.index)
                .map_err(|error| DiffError::Invalid(format!("zip lzma entry #{name}: {error}")))?;
            let mut compressed = Vec::with_capacity(reserve_for_declared(meta.compressed_size));
            read_bounded(&mut raw, self.max_file_bytes, &mut compressed)
                .map_err(|error| DiffError::Invalid(format!("zip lzma entry {name}: {error}")))?;
            if compressed.len() as u64 > self.max_file_bytes {
                ctx.warn(format!(
                    "{}: archive entry {name} exceeds the detailed-diff limit",
                    display_label(&self.label)
                ));
                ctx.omit();
                return Ok(None);
            }
            let data = decode_zip_lzma(&compressed, meta.size, meta.size)
                .map_err(|error| DiffError::Invalid(format!("zip lzma entry {name}: {error}")))?;
            if data.len() as u64 != meta.size {
                return Err(DiffError::Invalid(format!(
                    "zip lzma entry {name}: decoded size mismatch ({} != {})",
                    data.len(),
                    meta.size
                )));
            }
            let mut crc = flate2::Crc::new();
            crc.update(&data);
            if crc.sum() != meta.crc32 {
                return Err(DiffError::Invalid(format!(
                    "zip lzma entry {name}: CRC-32 mismatch (expected {:08x}, got {:08x})",
                    meta.crc32,
                    crc.sum()
                )));
            }
            if let Some(progress) = progress {
                progress.add_entry_bytes(data.len() as u64);
            }
            data
        } else if let Some(data) = self.read_uncompressed_fast(&meta) {
            if let Some(progress) = progress {
                progress.add_entry_bytes(data.len() as u64);
            }
            data
        } else {
            let mut archive = lock_unpoisoned(&self.archive);
            let mut entry = archive
                .by_index(meta.index)
                .map_err(|error| DiffError::Invalid(format!("zip entry {name}: {error}")))?;
            let mut data = Vec::new();
            // Read at most one byte past the declared size to detect a lying
            // header without materializing an unbounded stream.
            let mut limited = (&mut entry).take(meta.size.saturating_add(1));
            if let Some(progress) = progress {
                let mut buffer = vec![0u8; 256 * 1024];
                loop {
                    let read = limited.read(&mut buffer).map_err(|error| {
                        DiffError::Invalid(format!("zip entry {name}: {error}"))
                    })?;
                    if read == 0 {
                        break;
                    }
                    data.extend_from_slice(&buffer[..read]);
                    progress.add_entry_bytes(read as u64);
                }
            } else {
                limited
                    .read_to_end(&mut data)
                    .map_err(|error| DiffError::Invalid(format!("zip entry {name}: {error}")))?;
            }
            if data.len() as u64 > meta.size {
                return Err(DiffError::Invalid(format!(
                    "zip entry {name}: decoded data exceeds its declared size ({} > {})",
                    data.len(),
                    meta.size
                )));
            }
            if data.len() as u64 > self.max_file_bytes {
                ctx.warn(format!(
                    "{}: archive entry {name} exceeds the detailed-diff limit",
                    display_label(&self.label)
                ));
                ctx.omit();
                return Ok(None);
            }
            data
        };

        if !already_charged {
            if let Some(reservation) = reservation.as_mut()
                && !reservation.record(data.len() as u64)
            {
                ctx.budget_exhausted(&self.label);
                self.stopped.store(true, Ordering::Relaxed);
                return Ok(None);
            }
            lock_unpoisoned(&self.charged).insert(name.to_string());
        }
        Ok(Some(data))
    }

    fn stamp(&self, name: &str, ctx: &mut Ctx) -> Result<Option<EntryStamp>> {
        if let Some(stamp) = lock_unpoisoned(&self.stamps).get(name).cloned() {
            return Ok(Some(stamp));
        }
        let Some(data) = self.read(name, ctx)? else {
            return Ok(None);
        };
        let stamp = EntryStamp {
            hash: hex_bytes(&Sha256::digest(&data)),
            size: data.len() as u64,
            kind: detect_bytes(name, &data),
        };
        lock_unpoisoned(&self.stamps).insert(name.to_string(), stamp.clone());
        Ok(Some(stamp))
    }
}

#[derive(Debug, Clone)]
enum SliceData {
    Range(usize, usize),
    Owned(Vec<u8>),
}

#[derive(Debug, Clone)]
struct SliceEntryMeta {
    data: SliceData,
    size: u64,
}

const SLICE_FILE_CACHE_BYTES: usize = 512 * 1024;

struct SliceFileCache {
    file: fs::File,
    buffer: Vec<u8>,
    start: u64,
    len: usize,
}

impl SliceFileCache {
    fn new(file: fs::File) -> Self {
        Self {
            file,
            buffer: vec![0u8; SLICE_FILE_CACHE_BYTES],
            start: 0,
            len: 0,
        }
    }

    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> std::io::Result<()> {
        if out.is_empty() {
            return Ok(());
        }
        let end = offset.checked_add(out.len() as u64).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "range overflow")
        })?;
        if self.len > 0
            && offset >= self.start
            && self
                .start
                .checked_add(self.len as u64)
                .is_some_and(|cache_end| end <= cache_end)
        {
            let relative = (offset - self.start) as usize;
            out.copy_from_slice(&self.buffer[relative..relative + out.len()]);
            return Ok(());
        }
        if out.len() >= self.buffer.len() {
            self.file.seek(SeekFrom::Start(offset))?;
            self.file.read_exact(out)?;
            self.len = 0;
            return Ok(());
        }
        self.file.seek(SeekFrom::Start(offset))?;
        let mut total = 0usize;
        while total < self.buffer.len() {
            let read = self.file.read(&mut self.buffer[total..])?;
            if read == 0 {
                break;
            }
            total += read;
        }
        self.start = offset;
        self.len = total;
        if total < out.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "short read from archive",
            ));
        }
        out.copy_from_slice(&self.buffer[..out.len()]);
        Ok(())
    }
}

enum SliceSource<'a> {
    Memory(&'a [u8]),
    File(Mutex<SliceFileCache>),
}

/// Streaming reader for uncompressed TAR and other seekable archives. The
/// catalog scan records each payload's byte range; payload bytes are sliced on
/// demand instead of being copied into a map for both sides. Compressed TAR
/// streams keep the materialising reader because seeking inside a compressed
/// stream is not generally possible. Large top-level TAR files use a
/// file-backed source so the archive itself is never materialized in memory.
struct SliceStream<'a> {
    source: SliceSource<'a>,
    entries: BTreeMap<String, SliceEntryMeta>,
    charged: Mutex<BTreeSet<String>>,
    stamps: Mutex<BTreeMap<String, EntryStamp>>,
    stopped: AtomicBool,
    max_file_bytes: u64,
    label: String,
}

impl SliceStream<'_> {
    fn read_range(&self, name: &str, offset: usize, size: usize) -> Result<Vec<u8>> {
        match &self.source {
            SliceSource::Memory(bytes) => {
                let end = offset.checked_add(size).ok_or_else(|| {
                    DiffError::Invalid(format!("archive entry {name}: payload offset overflow"))
                })?;
                let Some(data) = bytes.get(offset..end) else {
                    return Err(DiffError::Invalid(format!(
                        "archive entry {name}: payload exceeds archive size"
                    )));
                };
                Ok(data.to_vec())
            }
            SliceSource::File(file) => {
                let offset = u64::try_from(offset).map_err(|_| {
                    DiffError::Invalid(format!("archive entry {name}: payload offset overflow"))
                })?;
                let mut data = vec![0u8; size];
                let mut file = lock_unpoisoned(file);
                file.read_at(offset, &mut data).map_err(|error| {
                    DiffError::Invalid(format!("archive entry {name}: read: {error}"))
                })?;
                Ok(data)
            }
        }
    }

    fn read(&self, name: &str, ctx: &mut Ctx) -> Result<Option<Vec<u8>>> {
        if self.stopped.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let Some(meta) = self.entries.get(name) else {
            return Ok(None);
        };
        if meta.size > self.max_file_bytes {
            ctx.warn(format!(
                "{}: archive entry {name} is larger than the detailed-diff limit",
                display_label(&self.label)
            ));
            ctx.omit();
            return Ok(None);
        }
        let already_charged = { lock_unpoisoned(&self.charged).contains(name) };
        let budget = ctx.budget.clone();
        let mut reservation = if already_charged {
            None
        } else {
            let Some(reservation) = budget.reserve(meta.size) else {
                ctx.budget_exhausted(&self.label);
                self.stopped.store(true, Ordering::Relaxed);
                return Ok(None);
            };
            Some(reservation)
        };
        let data = match &meta.data {
            SliceData::Owned(data) => data.clone(),
            SliceData::Range(offset, size) => self.read_range(name, *offset, *size)?,
        };
        if data.len() as u64 > self.max_file_bytes {
            ctx.warn(format!(
                "{}: archive entry {name} exceeds the detailed-diff limit",
                display_label(&self.label)
            ));
            ctx.omit();
            return Ok(None);
        }
        if !already_charged {
            if let Some(reservation) = reservation.as_mut()
                && !reservation.record(data.len() as u64)
            {
                ctx.budget_exhausted(&self.label);
                self.stopped.store(true, Ordering::Relaxed);
                return Ok(None);
            }
            lock_unpoisoned(&self.charged).insert(name.to_string());
        }
        Ok(Some(data))
    }

    fn stamp(&self, name: &str, ctx: &mut Ctx) -> Result<Option<EntryStamp>> {
        if let Some(stamp) = lock_unpoisoned(&self.stamps).get(name).cloned() {
            return Ok(Some(stamp));
        }
        let Some(data) = self.read(name, ctx)? else {
            return Ok(None);
        };
        let stamp = EntryStamp {
            hash: hex_bytes(&Sha256::digest(&data)),
            size: data.len() as u64,
            kind: detect_bytes(name, &data),
        };
        lock_unpoisoned(&self.stamps).insert(name.to_string(), stamp.clone());
        Ok(Some(stamp))
    }
}

impl StreamEntries for SliceStream<'_> {
    fn names(&self) -> Vec<&str> {
        self.entries.keys().map(String::as_str).collect()
    }

    fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    fn size(&self, name: &str) -> Option<u64> {
        self.entries.get(name).map(|meta| meta.size)
    }

    fn read(&self, name: &str, ctx: &mut Ctx) -> Result<Option<Vec<u8>>> {
        SliceStream::read(self, name, ctx)
    }

    fn stamp(&self, name: &str, ctx: &mut Ctx) -> Result<Option<EntryStamp>> {
        SliceStream::stamp(self, name, ctx)
    }

    fn equal_without_materializing(
        &self,
        key: &str,
        other: &Self,
        other_key: &str,
    ) -> Option<bool> {
        if self.stopped() || other.stopped() {
            return None;
        }
        let left = self.entries.get(key)?;
        let right = other.entries.get(other_key)?;
        if left.size != right.size {
            return None;
        }
        match (&left.data, &right.data) {
            (SliceData::Owned(left), SliceData::Owned(right)) => Some(left == right),
            (
                SliceData::Range(left_offset, left_size),
                SliceData::Range(right_offset, right_size),
            ) => {
                if left_size != right_size {
                    return None;
                }
                match (&self.source, &other.source) {
                    (SliceSource::Memory(left_bytes), SliceSource::Memory(right_bytes)) => {
                        let left_end = left_offset.checked_add(*left_size)?;
                        let right_end = right_offset.checked_add(*right_size)?;
                        Some(
                            left_bytes.get(*left_offset..left_end)?
                                == right_bytes.get(*right_offset..right_end)?,
                        )
                    }
                    (SliceSource::File(left_file), SliceSource::File(right_file)) => {
                        compare_file_ranges(
                            left_file,
                            *left_offset,
                            right_file,
                            *right_offset,
                            *left_size,
                        )
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }
}

fn compare_file_ranges(
    left_file: &Mutex<SliceFileCache>,
    left_offset: usize,
    right_file: &Mutex<SliceFileCache>,
    right_offset: usize,
    size: usize,
) -> Option<bool> {
    let mut left = lock_unpoisoned(left_file);
    let mut right = lock_unpoisoned(right_file);
    let mut left_offset = u64::try_from(left_offset).ok()?;
    let mut right_offset = u64::try_from(right_offset).ok()?;
    let mut left_buffer = [0u8; 32 * 1024];
    let mut right_buffer = [0u8; 32 * 1024];
    let mut remaining = size;
    while remaining > 0 {
        let chunk = remaining.min(left_buffer.len());
        left.read_at(left_offset, &mut left_buffer[..chunk]).ok()?;
        right
            .read_at(right_offset, &mut right_buffer[..chunk])
            .ok()?;
        if left_buffer[..chunk] != right_buffer[..chunk] {
            return Some(false);
        }
        remaining -= chunk;
        left_offset += chunk as u64;
        right_offset += chunk as u64;
    }
    Some(true)
}
/// Shared budget for the total unpacked bytes a comparison may produce.
///
/// Every archive reader and decompressor charges the bytes it materializes.
/// Charging is atomic so rayon workers cannot race past the cap. Readers that
/// know an entry's declared size reserve it before decompressing, then settle
/// the reservation against the bytes actually produced; this prevents a large
/// entry from being fully materialized before its cost is visible to other
/// workers. Once the budget is spent it stays spent.
#[derive(Debug)]
pub struct ResourceBudget {
    max_expanded_bytes: u64,
    expanded_bytes: AtomicU64,
    exhausted: AtomicBool,
}

impl Default for ResourceBudget {
    fn default() -> Self {
        Self::new(UNLIMITED_FILE_BYTES)
    }
}

impl ResourceBudget {
    pub fn new(max_expanded_bytes: u64) -> Self {
        Self {
            max_expanded_bytes,
            expanded_bytes: AtomicU64::new(0),
            exhausted: AtomicBool::new(false),
        }
    }

    pub fn max_expanded_bytes(&self) -> u64 {
        self.max_expanded_bytes
    }

    pub fn expanded_bytes(&self) -> u64 {
        self.expanded_bytes.load(Ordering::Acquire)
    }

    pub fn is_exhausted(&self) -> bool {
        self.exhausted.load(Ordering::Acquire)
    }

    /// Charges `bytes` of unpacked data; `false` means the budget is spent and
    /// the caller must stop materializing more data.
    ///
    /// The newest toolchains deprecate `fetch_update` in favour of a renamed
    /// `try_update`, which does not exist on the versions this crate compiles
    /// against, so the deprecation lint is silenced here.
    #[allow(deprecated)]
    pub fn charge(&self, bytes: u64) -> bool {
        if self.is_exhausted() {
            return false;
        }
        let charged = self
            .expanded_bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                if self.is_exhausted() {
                    return None;
                }
                current
                    .checked_add(bytes)
                    .filter(|total| *total <= self.max_expanded_bytes)
            })
            .is_ok();
        if charged && self.is_exhausted() {
            self.release(bytes);
            return false;
        }
        charged
    }

    /// Atomically reserves `bytes` of the budget before the caller starts
    /// materializing data. The reservation counts towards `expanded_bytes`
    /// while it is held; dropping the guard returns the unused portion after
    /// the caller records the actual number of bytes produced.
    #[allow(deprecated)]
    pub fn reserve(&self, bytes: u64) -> Option<BudgetReservation<'_>> {
        if self.is_exhausted() {
            return None;
        }
        self.expanded_bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                if self.is_exhausted() {
                    return None;
                }
                current
                    .checked_add(bytes)
                    .filter(|total| *total <= self.max_expanded_bytes)
            })
            .ok()?;
        if self.is_exhausted() {
            self.release(bytes);
            return None;
        }
        Some(BudgetReservation {
            budget: self,
            reserved: bytes,
            used: 0,
        })
    }

    #[allow(deprecated)]
    fn release(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let _ = self
            .expanded_bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                Some(current.saturating_sub(bytes))
            });
    }

    /// Latches exhaustion and returns `true` only for the caller that first
    /// observed it, so the warning is emitted once across all workers.
    pub fn announce_exhaustion(&self) -> bool {
        !self.exhausted.swap(true, Ordering::AcqRel)
    }
}

/// An in-flight [`ResourceBudget`] reservation. The unused part of the
/// reservation is returned automatically when this guard is dropped, including
/// on error paths.
#[derive(Debug)]
pub struct BudgetReservation<'a> {
    budget: &'a ResourceBudget,
    reserved: u64,
    used: u64,
}

impl BudgetReservation<'_> {
    pub fn reserved(&self) -> u64 {
        self.reserved
    }

    pub fn used(&self) -> u64 {
        self.used
    }

    /// Records bytes that were actually materialized. Returns `false` if the
    /// caller tries to exceed the reservation; nothing is recorded in that
    /// case.
    pub fn record(&mut self, bytes: u64) -> bool {
        let Some(next) = self.used.checked_add(bytes) else {
            return false;
        };
        if next > self.reserved {
            return false;
        }
        self.used = next;
        true
    }
}

impl Drop for BudgetReservation<'_> {
    fn drop(&mut self) {
        self.budget.release(self.reserved.saturating_sub(self.used));
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub struct DiffOptions {
    pub context: usize,
    pub max_hunks: usize,
    /// Display-only concise cap. It limits how much detail readers build and
    /// keep, but never changes comparison completeness or exit codes.
    #[serde(default)]
    pub concise_limit: Option<usize>,
    pub max_rows: usize,
    pub max_file_bytes: u64,
    pub max_dir_entries: usize,
    pub max_zip_entries: usize,
    pub max_json_changes: usize,
    pub max_table_rows: usize,
    pub max_workbook_cells: usize,
    #[serde(default = "default_max_doc_blocks")]
    pub max_doc_blocks: usize,
    #[serde(default = "default_max_slides")]
    pub max_slides: usize,
    pub max_depth: usize,
    pub key_column: Option<String>,
    #[serde(default)]
    pub ignore_columns: Vec<String>,
    #[serde(default)]
    pub numeric_tolerance: f64,
    #[serde(default)]
    pub compare_formulas: bool,
    pub excludes: Vec<String>,
    /// Optional ProGuard/R8 mapping.txt used by APK/DEX comparisons.
    #[serde(default)]
    pub mapping: Option<PathBuf>,
    pub mode: DiffMode,
    pub ignore_comments: bool,
    pub ignore_whitespace: bool,
    pub ignore_case: bool,
    #[serde(default)]
    pub image_threshold: f64,
    pub ocr: Option<crate::ocr::OcrOptions>,
    #[serde(default)]
    pub pdf_visual: Option<crate::pdf_visual::PdfVisualOptions>,
    #[serde(default)]
    pub pdf_visual_output: Option<PathBuf>,
    #[serde(default)]
    pub decompile: Option<DecompileOptions>,
    /// Worker threads for directory/archive entry comparison. 0 uses the
    /// rayon global pool; 1 disables parallelism; default 4.
    #[serde(default = "default_jobs")]
    pub jobs: usize,
    /// Lazy/minimal-memory mode: avoid initializing unrelated parser state,
    /// defer optional mappings, skip eager worker pools, and stream equal,
    /// binary and large UTF-8 text files instead of materializing both sides.
    #[serde(default)]
    pub lazy: bool,
    /// Total unpacked bytes (archive entries, decompressed streams, every
    /// nesting level, both sides) one comparison may materialize.
    #[serde(default = "default_max_expanded_bytes")]
    pub max_expanded_bytes: u64,
    /// Bytes of file contents the parallel workers may hold in flight at the
    /// same time; `0` disables the bound.
    #[serde(default = "default_max_inflight_bytes")]
    pub max_inflight_bytes: u64,
    /// Compare only the selected SHA digest of each input instead of
    /// performing a semantic or byte-level diff.
    #[serde(default)]
    pub hash_algorithm: Option<HashAlgorithm>,
}

fn default_jobs() -> usize {
    4
}

fn default_max_expanded_bytes() -> u64 {
    DEFAULT_MAX_EXPANDED_BYTES
}

fn default_max_inflight_bytes() -> u64 {
    DEFAULT_MAX_INFLIGHT_BYTES
}

fn default_max_doc_blocks() -> usize {
    10_000
}

fn default_max_slides() -> usize {
    2_000
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            context: 3,
            max_hunks: 200,
            concise_limit: None,
            max_rows: 200,
            max_file_bytes: 64 * 1024 * 1024,
            max_dir_entries: 10_000,
            max_zip_entries: 2_000,
            max_json_changes: 500,
            max_table_rows: 500,
            max_workbook_cells: 5_000,
            max_doc_blocks: 10_000,
            max_slides: 2_000,
            max_depth: 32,
            key_column: None,
            ignore_columns: Vec::new(),
            numeric_tolerance: 0.0,
            compare_formulas: false,
            excludes: Vec::new(),
            mapping: None,
            mode: DiffMode::Text,
            ignore_comments: false,
            ignore_whitespace: false,
            ignore_case: false,
            image_threshold: 0.0,
            ocr: None,
            pdf_visual: None,
            pdf_visual_output: None,
            decompile: None,
            jobs: 4,
            lazy: false,
            max_expanded_bytes: DEFAULT_MAX_EXPANDED_BYTES,
            max_inflight_bytes: DEFAULT_MAX_INFLIGHT_BYTES,
            hash_algorithm: None,
        }
    }
}

pub struct DiffEngine {
    options: DiffOptions,
    progress: Option<ProgressHandle>,
    gate: InflightGate,
    mapping: OnceLock<std::result::Result<Option<Arc<mapping::ProguardMapping>>, String>>,
}

impl DiffEngine {
    pub fn new(options: DiffOptions) -> Self {
        let gate = InflightGate::new(options.max_inflight_bytes);
        Self {
            gate,
            options,
            progress: None,
            mapping: OnceLock::new(),
        }
    }

    fn proguard_mapping(&self) -> Result<Option<Arc<mapping::ProguardMapping>>> {
        let loaded = self
            .mapping
            .get_or_init(|| match self.options.mapping.as_ref() {
                Some(path) => mapping::ProguardMapping::from_file(path)
                    .map(Arc::new)
                    .map(Some)
                    .map_err(|error| error.to_string()),
                None => Ok(None),
            });
        match loaded {
            Ok(Some(mapping)) => Ok(Some(mapping.clone())),
            Ok(None) => Ok(None),
            Err(error) => Err(DiffError::Invalid(format!("mapping: {error}"))),
        }
    }

    pub fn with_progress(mut self, progress: ProgressHandle) -> Self {
        self.progress = Some(progress);
        self
    }

    fn entry_progress(&self, key: &str, total_bytes: u64) -> Option<EntryProgress> {
        // Tiny entries finish faster than a terminal refresh; showing a bar
        // for each of 10k+ files costs more than it communicates.
        const MIN_ENTRY_PROGRESS_BYTES: u64 = 128 * 1024;
        if total_bytes < MIN_ENTRY_PROGRESS_BYTES {
            return None;
        }
        self.progress
            .as_ref()
            .and_then(|progress| progress.try_start_entry(key, total_bytes))
    }

    pub fn options(&self) -> &DiffOptions {
        &self.options
    }

    /// True when a structured/change cap was lowered purely for concise display.
    fn structured_cap_is_display_only(&self) -> bool {
        self.options
            .concise_limit
            .is_some_and(|limit| limit < self.options.max_json_changes)
    }

    /// True when the hunk/token/tree cap was lowered purely for concise display.
    fn hunk_cap_is_display_only(&self) -> bool {
        self.options
            .concise_limit
            .is_some_and(|limit| limit <= self.options.max_hunks)
    }

    pub fn compare(&self, left: &Path, right: &Path) -> Result<DiffReport> {
        let started = Instant::now();
        let _parallel_scope = crate::parallel::scope_for_jobs(self.options.jobs);
        if let Some(algorithm) = self.options.hash_algorithm {
            return self.compare_hashes(left, right, algorithm, started);
        }
        if !self.options.lazy {
            // Eager validation is part of the historical default contract; lazy
            // mode loads the mapping only if a DEX/APK entry actually uses it.
            let _mapping = self.proguard_mapping()?;
        }
        let left_kind = detect_file(left);
        let right_kind = detect_file(right);
        let mut ctx = Ctx {
            budget: Arc::new(ResourceBudget::new(self.options.max_expanded_bytes)),
            excludes: self.build_excludes()?.map(Arc::new),
            ..Ctx::default()
        };
        if let Some(progress) = &self.progress {
            progress.start("Comparing");
        }
        let result = self.compare_paths(left, right, "", 0, &mut ctx);
        let root = match result {
            Ok(root) => root,
            Err(error) => {
                if let Some(progress) = &self.progress {
                    progress.finish();
                }
                return Err(error);
            }
        };
        let difference_ratio = root_difference_ratio(&root);
        let completely_different =
            difference_ratio.is_some_and(|ratio| ratio > COMPLETELY_DIFFERENT_THRESHOLD);
        let completeness = root.completeness_of();
        let expanded_bytes = ctx.budget.expanded_bytes();
        let mut report = DiffReport::new(
            ArtifactInfo::from_path(left, left_kind),
            ArtifactInfo::from_path(right, right_kind),
            root.status,
            ctx.summary,
            root,
        );
        report.warnings = ctx.warnings;
        report.elapsed_ms = started.elapsed().as_millis();
        report.completely_different = completely_different;
        report.difference_ratio = difference_ratio;
        report.completeness = completeness;
        report.expanded_bytes = expanded_bytes;
        if let Some(options) = &self.options.decompile
            && options.allow_native
            && left_kind == FileKind::Executable
            && right_kind == FileKind::Executable
        {
            if let Some(progress) = &self.progress {
                progress.set_message("Disassembling code");
            }
            let mut disassembly = crate::disassembly::DisassemblyOptions::new(
                options.objdump.clone(),
                self.options.context,
                self.options.max_hunks,
            );
            disassembly.max_lines = options.max_lines;
            let decompiled = crate::panic_guard::catch_silent(|| {
                crate::disassembly::compare_paths(left, right, &disassembly)
            })
            .unwrap_or_else(|()| Err("native disassembly panicked".to_string()));
            match decompiled {
                Ok(decompiled) => report.decompiled = Some(decompiled),
                Err(error) => report
                    .warnings
                    .push(format!("decompilation failed: {error}")),
            }
        }
        if let Some(progress) = &self.progress {
            progress.finish();
        }
        Ok(report)
    }

    fn compare_hashes(
        &self,
        left: &Path,
        right: &Path,
        algorithm: HashAlgorithm,
        started: Instant,
    ) -> Result<DiffReport> {
        if let Some(progress) = &self.progress {
            progress.start("Hashing");
        }
        let excludes = self.build_excludes()?;
        let (left_hash, left_size, left_kind) =
            hash_artifact_path(left, algorithm, excludes.as_ref())?;
        let (right_hash, right_size, right_kind) =
            hash_artifact_path(right, algorithm, excludes.as_ref())?;
        let equal = left_hash == right_hash;
        let status = if equal {
            DiffStatus::Equal
        } else {
            DiffStatus::Different
        };
        let root = DiffNode::new(
            "",
            status,
            DiffBody::Hash(HashDiff {
                algorithm: algorithm.label().to_string(),
                bits: algorithm.bits(),
                left: left_hash,
                right: right_hash,
                equal,
            }),
        );
        let summary = Summary {
            files_compared: 1,
            files_equal: usize::from(equal),
            files_changed: usize::from(!equal),
            ..Summary::default()
        };
        let mut report = DiffReport::new(
            ArtifactInfo {
                path: left.display().to_string(),
                kind: left_kind,
                size: left_size,
            },
            ArtifactInfo {
                path: right.display().to_string(),
                kind: right_kind,
                size: right_size,
            },
            status,
            summary,
            root,
        );
        report.elapsed_ms = started.elapsed().as_millis();
        if let Some(progress) = &self.progress {
            progress.finish();
        }
        Ok(report)
    }

    fn compare_paths(
        &self,
        left: &Path,
        right: &Path,
        label: &str,
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        if depth > self.options.max_depth {
            return Ok(depth_limit_node(label, "maximum recursion depth reached"));
        }

        let left_meta = fs::metadata(left)?;
        let right_meta = fs::metadata(right)?;

        if left_meta.is_dir() && right_meta.is_dir() {
            if !can_expand(depth, self.options.max_depth) {
                return Ok(depth_limit_node(label, "directory depth limit reached"));
            }
            return self.compare_directories(left, right, label, depth, ctx);
        }

        if left_meta.is_dir() || right_meta.is_dir() {
            let note = if left_meta.is_dir() {
                "left side is a directory, right side is a file"
            } else {
                "left side is a file, right side is a directory"
            };
            ctx.warn(format!("{label}: {note}"));
            return Ok(DiffNode::new(
                label,
                DiffStatus::Different,
                DiffBody::Unsupported(UnsupportedInfo {
                    note: note.to_string(),
                }),
            ));
        }

        self.compare_files(left, right, &left_meta, &right_meta, label, depth, ctx)
    }

    /// Fast path for small directory entries: one open/read per side without
    /// redundant metadata or header-opening syscalls. Files larger than 64 KiB
    /// or the configured per-file limit fall back to `compare_paths` so the
    /// shared in-flight gate and streaming limits still apply.
    fn compare_small_regular_files(
        &self,
        left: &Path,
        right: &Path,
        label: &str,
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<Option<DiffNode>> {
        const SMALL_FILE_BYTES: u64 = 64 * 1024;
        const INLINE_BYTES: usize = 4096;
        let max = self.options.max_file_bytes.min(SMALL_FILE_BYTES);
        let mut left_inline = [0u8; INLINE_BYTES];
        let mut right_inline = [0u8; INLINE_BYTES];
        #[allow(unused_assignments)]
        let mut left_owned: Option<Vec<u8>> = None;
        #[allow(unused_assignments)]
        let mut right_owned: Option<Vec<u8>> = None;
        let (left_bytes, right_bytes): (&[u8], &[u8]) = if max >= INLINE_BYTES as u64 {
            let cap = max.saturating_add(1);
            let read_rest = |mut file: fs::File, already: &[u8]| -> Result<Option<Vec<u8>>> {
                let reserve = file
                    .metadata()
                    .map(|metadata| metadata.len().min(cap))
                    .unwrap_or(0);
                let capacity = usize::try_from(reserve).unwrap_or(0).max(already.len());
                let mut bytes = Vec::with_capacity(capacity);
                bytes.extend_from_slice(already);
                let remaining = cap.saturating_sub(already.len() as u64);
                if remaining > 0 {
                    let mut limited = (&mut file).take(remaining);
                    limited.read_to_end(&mut bytes)?;
                }
                if bytes.len() as u64 > max {
                    return Ok(None);
                }
                Ok(Some(bytes))
            };
            // Keep the historical open order: a left file over the limit
            // returns None before the right side is opened.
            let mut left_file = fs::File::open(left)?;
            let left_read = read_up_to(&mut left_file, &mut left_inline)?;
            if left_read < INLINE_BYTES {
                let mut right_file = fs::File::open(right)?;
                let right_read = read_up_to(&mut right_file, &mut right_inline)?;
                if right_read < INLINE_BYTES {
                    (&left_inline[..left_read], &right_inline[..right_read])
                } else {
                    let Some(bytes) = read_rest(right_file, &right_inline[..right_read])? else {
                        return Ok(None);
                    };
                    right_owned = Some(bytes);
                    (
                        &left_inline[..left_read],
                        right_owned.as_deref().unwrap_or(&[]),
                    )
                }
            } else {
                let Some(bytes) = read_rest(left_file, &left_inline[..left_read])? else {
                    return Ok(None);
                };
                left_owned = Some(bytes);
                let mut right_file = fs::File::open(right)?;
                let right_read = read_up_to(&mut right_file, &mut right_inline)?;
                if right_read < INLINE_BYTES {
                    (
                        left_owned.as_deref().unwrap_or(&[]),
                        &right_inline[..right_read],
                    )
                } else {
                    let Some(bytes) = read_rest(right_file, &right_inline[..right_read])? else {
                        return Ok(None);
                    };
                    right_owned = Some(bytes);
                    (
                        left_owned.as_deref().unwrap_or(&[]),
                        right_owned.as_deref().unwrap_or(&[]),
                    )
                }
            }
        } else {
            let read_small = |path: &Path| -> Result<Option<Vec<u8>>> {
                let cap = max.saturating_add(1);
                let mut file = fs::File::open(path)?;
                let reserve = file
                    .metadata()
                    .map(|metadata| metadata.len().min(cap))
                    .unwrap_or(0);
                let mut bytes = Vec::with_capacity(usize::try_from(reserve).unwrap_or(0));
                let mut limited = (&mut file).take(cap);
                limited.read_to_end(&mut bytes)?;
                if bytes.len() as u64 > max {
                    return Ok(None);
                }
                Ok(Some(bytes))
            };
            let Some(bytes) = read_small(left)? else {
                return Ok(None);
            };
            left_owned = Some(bytes);
            let Some(bytes) = read_small(right)? else {
                return Ok(None);
            };
            right_owned = Some(bytes);
            (
                left_owned.as_deref().unwrap_or(&[]),
                right_owned.as_deref().unwrap_or(&[]),
            )
        };
        let hint = left
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| Cow::Borrowed(""));
        let right_name = right
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| Cow::Borrowed(""));
        let (left_kind, right_kind) = if left_bytes == right_bytes && hint == right_name {
            let kind = detect_header_bytes(&hint, left_bytes);
            (kind, kind)
        } else {
            (
                detect_header_bytes(&hint, left_bytes),
                detect_header_bytes(&right_name, right_bytes),
            )
        };
        let kind = effective_kind(left_kind, right_kind);
        if left_kind != right_kind {
            warn_type_mismatch(label, left_kind, right_kind, ctx);
        }
        if let Some(node) =
            self.compare_special_file_node(left, right, label, left_kind, right_kind, ctx)
        {
            record_file_result(&node, ctx);
            return Ok(Some(node));
        }
        if left_bytes == right_bytes && self.options.pdf_visual.is_none() {
            let node = equal_node(label, kind, "files are byte-identical");
            record_file_result(&node, ctx);
            return Ok(Some(node));
        }
        let mut node = self.compare_bytes_internal(
            label,
            &hint,
            left_bytes,
            right_bytes,
            left_kind,
            right_kind,
            depth,
            ctx,
        )?;
        if kind == FileKind::Pdf {
            self.attach_pdf_visual(&mut node, left, right, label, ctx);
        }
        record_file_result(&node, ctx);
        Ok(Some(node))
    }

    fn compare_special_file_node(
        &self,
        left: &Path,
        right: &Path,
        label: &str,
        left_kind: FileKind,
        right_kind: FileKind,
        ctx: &mut Ctx,
    ) -> Option<DiffNode> {
        if left_kind == FileKind::Pdf
            && right_kind == FileKind::Pdf
            && let Some(node) = self.compare_pdf_ocr(left, right, label, ctx)
        {
            return Some(node);
        }
        if left_kind == FileKind::Video
            && right_kind == FileKind::Video
            && let Some(node) = self.compare_video_files(left, right, label, ctx)
        {
            return Some(node);
        }
        if left_kind == FileKind::Audio
            && right_kind == FileKind::Audio
            && let Some(node) = self.compare_audio_files(left, right, label, ctx)
        {
            return Some(node);
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn compare_files(
        &self,
        left: &Path,
        right: &Path,
        left_meta: &fs::Metadata,
        right_meta: &fs::Metadata,
        label: &str,
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let hint = left
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| Cow::Borrowed(""));
        let right_name = right
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| Cow::Borrowed(""));
        let limit = self.options.max_file_bytes;

        // Files above the limit still get the path-based special comparators
        // before their summary-only streaming check.
        if left_meta.len() > limit || right_meta.len() > limit {
            let left_kind = detect_file(left);
            let right_kind = detect_file(right);
            let kind = effective_kind(left_kind, right_kind);
            warn_type_mismatch(label, left_kind, right_kind, ctx);
            if let Some(node) =
                self.compare_special_file_node(left, right, label, left_kind, right_kind, ctx)
            {
                record_file_result(&node, ctx);
                return Ok(node);
            }
            return self.stream_summary_node(
                label,
                left,
                right,
                left_meta.len(),
                right_meta.len(),
                kind,
                ctx,
            );
        }

        let input_bytes = left_meta.len().saturating_add(right_meta.len());
        // Lazy mode resolves the path-based comparators and cheap streaming
        // paths before either file is materialized. Only the parser selected
        // for the detected kinds can initialize; equal files, binary diffs and
        // large UTF-8 text diffs never hold both complete files in memory.
        let lazy_detected = if self.options.lazy {
            let left_kind = detect_file(left);
            let right_kind = detect_file(right);
            let kind = effective_kind(left_kind, right_kind);
            warn_type_mismatch(label, left_kind, right_kind, ctx);
            if let Some(node) =
                self.compare_special_file_node(left, right, label, left_kind, right_kind, ctx)
            {
                record_file_result(&node, ctx);
                return Ok(node);
            }
            if self.options.pdf_visual.is_none()
                && left_meta.len() == right_meta.len()
                && files_byte_identical(left, right)?
            {
                let node = equal_node(label, kind, "files are byte-identical");
                record_file_result(&node, ctx);
                return Ok(node);
            }
            if matches!(
                kind,
                FileKind::Binary | FileKind::Office | FileKind::Unknown
            ) && let Some(node) = self.compare_binary_files_lazy(
                label,
                left,
                right,
                left_meta.len(),
                right_meta.len(),
                kind,
                ctx,
            )? {
                record_file_result(&node, ctx);
                return Ok(node);
            }
            if kind == FileKind::Text
                && input_bytes >= 1024 * 1024
                && self.options.mode == DiffMode::Text
                && !self.options.ignore_comments
                && !self.options.ignore_whitespace
                && !self.options.ignore_case
                && let Some(window) = text_stream::try_text_window(
                    left,
                    right,
                    left_meta.len(),
                    right_meta.len(),
                    self.options.context,
                )?
            {
                let node = self.compare_text_window(label, window, ctx);
                record_file_result(&node, ctx);
                return Ok(node);
            }
            // File-backed archive readers keep only central-directory/catalog
            // metadata and one bounded entry batch in memory. In lazy mode use
            // them for every top-level ZIP/TAR, not only inputs above 8 MiB.
            if kind == FileKind::Zip
                && let Some(node) = self.try_compare_zip_files(left, right, label, depth, ctx)?
            {
                record_file_result(&node, ctx);
                return Ok(node);
            }
            if kind == FileKind::Tar
                && let Some(node) = self.try_compare_tar_files(left, right, label, depth, ctx)?
            {
                record_file_result(&node, ctx);
                return Ok(node);
            }
            Some((left_kind, right_kind, kind))
        } else {
            None
        };

        let large_zip = input_bytes >= 8 * 1024 * 1024
            && extension_kind(&hint) == Some(FileKind::Zip)
            && extension_kind(&right_name) == Some(FileKind::Zip);
        let large_tar = input_bytes >= 8 * 1024 * 1024
            && hint.to_ascii_lowercase().ends_with(".tar")
            && right_name.to_ascii_lowercase().ends_with(".tar");
        // Preserve the byte-identical shortcut (and its single-file summary)
        // for equal archives before entering the file-backed stream readers.
        // The extra sequential check only runs when both files have the same
        // length; different-length archives skip it entirely. Lazy mode already
        // performed the equality check above for every kind.
        if !self.options.lazy
            && (large_zip || large_tar)
            && left_meta.len() == right_meta.len()
            && files_byte_identical(left, right)?
        {
            let left_kind = extension_kind(&hint).unwrap_or(FileKind::Unknown);
            let right_kind = extension_kind(&right_name).unwrap_or(FileKind::Unknown);
            let kind = effective_kind(left_kind, right_kind);
            let node = equal_node(label, kind, "files are byte-identical");
            record_file_result(&node, ctx);
            return Ok(node);
        }
        // Large ZIP/APK/JAR inputs are compared directly from file-backed
        // archives: central-directory metadata and changed entries are read on
        // demand instead of materializing both archives in memory.
        if large_zip
            && let Some(node) = self.try_compare_zip_files(left, right, label, depth, ctx)?
        {
            record_file_result(&node, ctx);
            return Ok(node);
        }

        // Large plain TAR archives are compared through file-backed entry
        // ranges, avoiding loading both archives into memory at once.
        if large_tar
            && let Some(node) = self.try_compare_tar_files(left, right, label, depth, ctx)?
        {
            record_file_result(&node, ctx);
            return Ok(node);
        }

        // Large plain UTF-8 text files are compared through a bounded window:
        // only the changed middle plus context is materialized, instead of
        // keeping both complete files in memory. Lazy mode already attempted
        // the window above for every detected text pair.
        if !self.options.lazy
            && input_bytes >= 8 * 1024 * 1024
            && extension_kind(&hint) == Some(FileKind::Text)
            && extension_kind(&right_name) == Some(FileKind::Text)
            && self.options.mode == DiffMode::Text
            && !self.options.ignore_comments
            && !self.options.ignore_whitespace
            && !self.options.ignore_case
            && let Some(window) = text_stream::try_text_window(
                left,
                right,
                left_meta.len(),
                right_meta.len(),
                self.options.context,
            )?
        {
            let node = self.compare_text_window(label, window, ctx);
            record_file_result(&node, ctx);
            return Ok(node);
        }

        // The file may grow between the metadata check above and this read, so
        // the read itself is bounded (TOCTOU) and re-checked against the limit.
        // Bounded scheduler: acquire the in-flight footprint (left + right
        // file size) before the contents are materialized and release it when
        // the node is built, so the parallel work set stays inside
        // `max_inflight_bytes` no matter how many workers there are.
        let file_progress = depth == 0
            && input_bytes >= 2 * 1024 * 1024
            && self.progress.as_ref().is_some_and(ProgressHandle::enabled);
        if file_progress && let Some(progress) = &self.progress {
            progress
                .start_file_analysis(&format!("Analyzing {}", display_label(&hint)), input_bytes);
        }
        let permit = self.gate.acquire(input_bytes);
        let left_bytes = if file_progress {
            read_file_bounded_with_progress(
                left,
                limit,
                self.progress.as_ref().expect("file progress exists"),
                0,
                input_bytes,
            )?
        } else {
            read_file_bounded_hint(left, limit, Some(left_meta.len()))?
        };
        let right_bytes = if file_progress {
            read_file_bounded_with_progress(
                right,
                limit,
                self.progress.as_ref().expect("file progress exists"),
                left_meta.len(),
                input_bytes,
            )?
        } else {
            read_file_bounded_hint(right, limit, Some(right_meta.len()))?
        };

        // Detect from the bytes already in memory instead of opening both
        // files a second time just to sniff a 4 KiB header. In lazy mode the
        // bytes are only read after the path-based/streaming paths above were
        // not applicable, and the special comparators already ran once.
        let (left_kind, right_kind, kind) = if let Some(detected) = lazy_detected {
            detected
        } else {
            let left_kind = detect_header_bytes(&hint, &left_bytes);
            let right_kind = detect_header_bytes(&right_name, &right_bytes);
            let kind = effective_kind(left_kind, right_kind);
            warn_type_mismatch(label, left_kind, right_kind, ctx);
            if let Some(node) =
                self.compare_special_file_node(left, right, label, left_kind, right_kind, ctx)
            {
                record_file_result(&node, ctx);
                return Ok(node);
            }
            (left_kind, right_kind, kind)
        };

        if left_bytes.len() as u64 > limit || right_bytes.len() as u64 > limit {
            drop(permit);
            if lazy_detected.is_none()
                && let Some(node) =
                    self.compare_special_file_node(left, right, label, left_kind, right_kind, ctx)
            {
                record_file_result(&node, ctx);
                return Ok(node);
            }
            return self.stream_summary_node(
                label,
                left,
                right,
                left_bytes.len() as u64,
                right_bytes.len() as u64,
                kind,
                ctx,
            );
        }

        if file_progress && let Some(progress) = &self.progress {
            progress.set_message(&format!("Analyzing {}", display_label(&hint)));
        }

        if left_bytes == right_bytes && self.options.pdf_visual.is_none() {
            let node = equal_node(label, kind, "files are byte-identical");
            record_file_result(&node, ctx);
            return Ok(node);
        }

        // Containers keep their input buffer alive while expanding nested
        // entries. Holding the in-flight permit across that recursion can
        // deadlock the gate: children wait for capacity held by the parent
        // that is waiting for the children. Release the read permit first;
        // expanded payloads remain bounded by ResourceBudget and nested
        // document parts by Package/entry limits.
        if kind.retains_input_while_expanding() {
            drop(permit);
        }

        let mut node = self.compare_bytes_internal(
            label,
            &hint,
            &left_bytes,
            &right_bytes,
            left_kind,
            right_kind,
            depth,
            ctx,
        )?;
        if kind == FileKind::Pdf {
            self.attach_pdf_visual(&mut node, left, right, label, ctx);
        }
        record_file_result(&node, ctx);
        Ok(node)
    }

    fn attach_pdf_visual(
        &self,
        node: &mut DiffNode,
        left: &Path,
        right: &Path,
        label: &str,
        ctx: &mut Ctx,
    ) {
        let (Some(options), Some(base_output)) = (
            self.options.pdf_visual.as_ref(),
            self.options.pdf_visual_output.as_ref(),
        ) else {
            return;
        };
        let suffix = label
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
            .collect::<String>();
        let output_dir = if suffix.is_empty() {
            base_output.clone()
        } else {
            base_output.join(suffix)
        };
        match crate::pdf_visual::visual_pdf_diff(left, right, &output_dir, options) {
            Ok(report) => {
                let DiffBody::Document(document) = &mut node.body else {
                    ctx.warn(format!(
                        "{}: PDF visual comparison produced a non-document result",
                        display_label(label)
                    ));
                    return;
                };
                document.visual = Some(DocumentVisual {
                    kind: "pdf".to_string(),
                    output_dir: report.output_dir.display().to_string(),
                    report_html: report.report_html.display().to_string(),
                    report_pdf: report.report_pdf.display().to_string(),
                    report_json: report.report_json.display().to_string(),
                    pages_compared: report.pages_compared,
                    pages_added: report.pages_added,
                    pages_removed: report.pages_removed,
                    changed_pages: report.changed_pages,
                    pages: report
                        .pages
                        .iter()
                        .map(|page| VisualPage {
                            page: page.page,
                            differing_pixels: page.differing_pixels,
                            total_pixels: page.total_pixels,
                            diff_ratio: page.diff_ratio,
                        })
                        .collect(),
                });
            }
            Err(error) => ctx.warn(format!(
                "{}: PDF visual comparison failed ({error}); text diff is still available",
                display_label(label)
            )),
        }
    }

    /// Streaming byte comparison for files above the detailed-diff limit: a
    /// definitive same/different answer without loading either side.
    #[allow(clippy::too_many_arguments)]
    fn stream_summary_node(
        &self,
        label: &str,
        left: &Path,
        right: &Path,
        left_len: u64,
        right_len: u64,
        kind: FileKind,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let stream = compare_streams(left, right)?;
        ctx.summary.files_compared += 1;
        if stream.equal {
            ctx.summary.files_equal += 1;
            return Ok(equal_node(
                label,
                kind,
                "files are byte-identical (large-file streaming check)",
            ));
        }
        ctx.summary.files_changed += 1;
        ctx.summary.bytes_differing += stream.differing_bytes;
        ctx.warn(format!(
            "{}: file exceeds the {} byte detailed-diff limit; only a summary is shown",
            display_label(label),
            self.options.max_file_bytes
        ));
        Ok(DiffNode::new(
            label,
            DiffStatus::Different,
            DiffBody::Binary(BinaryDiff {
                left_len,
                right_len,
                differing_bytes: stream.differing_bytes,
                first_difference: stream.first_difference,
                rows: Vec::new(),
                tail: None,
                truncated: true,
            }),
        ))
    }

    /// Runs one parser in a child context. If a third-party parser panics on
    /// malformed input, its partial summary/warnings are discarded and the
    /// entry falls back to a byte comparison with a warning instead of
    /// aborting the whole comparison.
    fn compare_bytes_guarded<F>(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        ctx: &mut Ctx,
        parser_name: &str,
        operation: F,
    ) -> Result<DiffNode>
    where
        F: FnOnce(&mut Ctx) -> Result<DiffNode>,
    {
        let mut local = Ctx::child(ctx.excludes.clone(), ctx.budget.clone());
        match crate::panic_guard::catch_silent(|| operation(&mut local)) {
            Ok(result) => {
                ctx.merge(local);
                result
            }
            Err(()) => {
                ctx.warn(format!(
                    "{}: {parser_name} parser panicked; falling back to binary comparison",
                    display_label(label)
                ));
                Ok(self.compare_binary_bytes(label, left, right, ctx))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compare_bytes_internal(
        &self,
        label: &str,
        hint: &str,
        left: &[u8],
        right: &[u8],
        left_kind: FileKind,
        right_kind: FileKind,
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let kind = effective_kind(left_kind, right_kind);
        if is_arsc_name(hint) {
            return self.compare_bytes_guarded(label, left, right, ctx, "arsc", |local| {
                self.compare_arsc_bytes(label, left, right, local)
            });
        }
        if left == right {
            return Ok(equal_node(label, kind, "contents are byte-identical"));
        }

        // Parser registry: dispatch by the effective kind. Kinds without a
        // registered parser fall back to a binary comparison.
        let args = CompareArgs {
            label,
            hint,
            left,
            right,
            left_kind,
            right_kind,
            kind,
            depth,
        };
        match parser_for(kind) {
            Some(parser) => {
                self.compare_bytes_guarded(label, left, right, ctx, parser.name(), |local| {
                    parser.compare_bytes(self, args, local)
                })
            }
            None => Ok(self.compare_binary_bytes(label, left, right, ctx)),
        }
    }

    fn compare_token_bytes(
        &self,
        label: &str,
        hint: &str,
        left: &[u8],
        right: &[u8],
        ctx: &mut Ctx,
    ) -> Option<DiffNode> {
        let (language_name, language) = tokens::language_for_name(hint)?;
        let left_decoded = text::decode_text(left);
        let right_decoded = text::decode_text(right);
        let tokenize_options = tokens::TokenizeOptions {
            ignore_comments: self.options.ignore_comments,
            max_tokens: 200_000,
        };
        let left_tokens = match tokens::tokenize(&left_decoded.text, &language, tokenize_options) {
            Ok(tokens) => tokens,
            Err(error) => {
                ctx.warn(format!(
                    "{}: tokenization failed ({error}); falling back to text diff",
                    display_label(label)
                ));
                return None;
            }
        };
        let right_tokens = match tokens::tokenize(&right_decoded.text, &language, tokenize_options)
        {
            Ok(tokens) => tokens,
            Err(error) => {
                ctx.warn(format!(
                    "{}: tokenization failed ({error}); falling back to text diff",
                    display_label(label)
                ));
                return None;
            }
        };

        let result = tokens::compare_token_streams(
            language_name,
            &left_tokens,
            &right_tokens,
            self.options.max_hunks,
        );
        let lossy = self.warn_lossy_decoding(label, &left_decoded, &right_decoded, ctx);
        ctx.summary.tokens_added += result.added_tokens;
        ctx.summary.tokens_removed += result.removed_tokens;
        let status = if result.added_tokens == 0 && result.removed_tokens == 0 {
            DiffStatus::Equal
        } else {
            DiffStatus::Different
        };
        let detail_truncated = (result.truncated && !self.hunk_cap_is_display_only()) || lossy;
        Some(mark_truncation(
            DiffNode::new(
                label,
                status,
                DiffBody::Tokens(TokenDiff {
                    language: result.language,
                    added_tokens: result.added_tokens,
                    removed_tokens: result.removed_tokens,
                    chunks: result
                        .chunks
                        .into_iter()
                        .map(|chunk| TokenChunk {
                            tag: chunk.tag,
                            text: chunk.text,
                        })
                        .collect(),
                    truncated: result.truncated,
                }),
            ),
            false,
            detail_truncated,
        ))
    }

    fn compare_audio_files(
        &self,
        left: &Path,
        right: &Path,
        label: &str,
        ctx: &mut Ctx,
    ) -> Option<DiffNode> {
        use lofty::file::{AudioFile, TaggedFileExt};

        let left_file = match lofty::read_from_path(left) {
            Ok(file) => file,
            Err(error) => {
                ctx.warn(format!(
                    "{}: could not read audio metadata ({error}); falling back to binary",
                    display_label(label)
                ));
                return None;
            }
        };
        let right_file = match lofty::read_from_path(right) {
            Ok(file) => file,
            Err(error) => {
                ctx.warn(format!(
                    "{}: could not read audio metadata ({error}); falling back to binary",
                    display_label(label)
                ));
                return None;
            }
        };

        let left_properties = left_file.properties();
        let right_properties = right_file.properties();
        let mut property_changes = 0;
        if left_properties.duration() != right_properties.duration() {
            property_changes += 1;
        }
        if left_properties.audio_bitrate() != right_properties.audio_bitrate() {
            property_changes += 1;
        }
        if left_properties.sample_rate() != right_properties.sample_rate() {
            property_changes += 1;
        }
        if left_properties.channels() != right_properties.channels() {
            property_changes += 1;
        }

        let left_tags = audio_tags(&left_file);
        let right_tags = audio_tags(&right_file);
        let keys: BTreeSet<String> = left_tags.keys().chain(right_tags.keys()).cloned().collect();
        let mut tag_changes = Vec::new();
        for key in keys {
            let left_value = left_tags.get(&key).cloned();
            let right_value = right_tags.get(&key).cloned();
            if left_value != right_value {
                tag_changes.push(AudioTagChange {
                    key,
                    left: left_value,
                    right: right_value,
                });
            }
        }
        ctx.summary.audio_tag_changes += tag_changes.len();
        ctx.summary.audio_property_changes += property_changes;

        let content_differs = !compare_streams(left, right)
            .map(|result| result.equal)
            .unwrap_or(false);
        let waveform = match (
            crate::diff::media::audio_waveform(left),
            crate::diff::media::audio_waveform(right),
        ) {
            (Ok(left), Ok(right)) => Some(crate::diff::media::waveform_diff(left, right)),
            _ => None,
        };
        let status = if tag_changes.is_empty() && property_changes == 0 && !content_differs {
            DiffStatus::Equal
        } else {
            DiffStatus::Different
        };
        Some(DiffNode::new(
            label,
            status,
            DiffBody::Audio(AudioDiff {
                left_format: format!("{:?}", left_file.file_type()),
                right_format: format!("{:?}", right_file.file_type()),
                left_duration_ms: left_properties.duration().as_millis(),
                right_duration_ms: right_properties.duration().as_millis(),
                left_bitrate: left_properties.audio_bitrate(),
                right_bitrate: right_properties.audio_bitrate(),
                left_sample_rate: left_properties.sample_rate(),
                right_sample_rate: right_properties.sample_rate(),
                left_channels: left_properties.channels(),
                right_channels: right_properties.channels(),
                tags: tag_changes,
                content_differs,
                waveform,
            }),
        ))
    }

    fn compare_video_files(
        &self,
        left: &Path,
        right: &Path,
        label: &str,
        ctx: &mut Ctx,
    ) -> Option<DiffNode> {
        let left_value = match crate::diff::media::video_value(left) {
            Ok(value) => value,
            Err(error) => {
                ctx.warn(format!(
                    "{}: could not read video metadata ({error}); falling back to binary",
                    display_label(label)
                ));
                return None;
            }
        };
        let right_value = match crate::diff::media::video_value(right) {
            Ok(value) => value,
            Err(error) => {
                ctx.warn(format!(
                    "{}: could not read video metadata ({error}); falling back to binary",
                    display_label(label)
                ));
                return None;
            }
        };
        let diff = structured::compare_values(
            "video",
            &left_value,
            &right_value,
            self.options.max_json_changes,
        );
        ctx.summary.structured_changes += diff.changes.len();
        let status = if diff.changes.is_empty() {
            DiffStatus::Equal
        } else {
            DiffStatus::Different
        };
        let detail_truncated = diff.truncated && !self.structured_cap_is_display_only();
        Some(mark_truncation(
            DiffNode::new(label, status, DiffBody::Structured(diff)),
            false,
            detail_truncated,
        ))
    }

    fn compare_pdf_ocr(
        &self,
        left: &Path,
        right: &Path,
        label: &str,
        ctx: &mut Ctx,
    ) -> Option<DiffNode> {
        let ocr_options = self.options.ocr.as_ref()?;
        if ocr_options.pdftoppm.is_none() {
            ctx.warn(format!(
                "{}: PDF OCR requires pdftoppm; using PDF text layer",
                display_label(label)
            ));
            return None;
        }
        match (
            crate::ocr::ocr_pdf_text(left, ocr_options),
            crate::ocr::ocr_pdf_text(right, ocr_options),
        ) {
            (Ok((left_text, left_truncated)), Ok((right_text, right_truncated)))
                if !left_text.trim().is_empty() || !right_text.trim().is_empty() =>
            {
                ctx.warn(format!(
                    "{}: compared OCR text from rendered PDF pages ({})",
                    display_label(label),
                    ocr_options.language
                ));
                let truncated = left_truncated || right_truncated;
                if truncated {
                    ctx.warn(format!(
                        "{}: OCR page limit ({}) reached; later pages were not compared",
                        display_label(label),
                        ocr_options.max_pages
                    ));
                }
                Some(
                    self.compare_text_strings(
                        label,
                        &left_text,
                        &right_text,
                        "poppler+tesseract",
                        "poppler+tesseract",
                        "pdf-ocr",
                        FileKind::Pdf,
                        ctx,
                    )
                    .with_completeness(if truncated {
                        ComparisonCompleteness::Truncated
                    } else {
                        ComparisonCompleteness::Complete
                    }),
                )
            }
            (Ok(_), Ok(_)) => {
                ctx.warn(format!(
                    "{}: PDF OCR produced no text; using PDF text layer",
                    display_label(label)
                ));
                None
            }
            (left_result, right_result) => {
                let error = left_result
                    .err()
                    .or_else(|| right_result.err())
                    .map(|error| error.to_string())
                    .unwrap_or_default();
                ctx.warn(format!(
                    "{}: PDF OCR failed ({error}); using PDF text layer",
                    display_label(label)
                ));
                None
            }
        }
    }

    fn compare_tree_bytes(
        &self,
        label: &str,
        hint: &str,
        left: &[u8],
        right: &[u8],
        ctx: &mut Ctx,
    ) -> Option<DiffNode> {
        let (language_name, language) = tokens::language_for_name(hint)?;
        let left_decoded = text::decode_text(left);
        let right_decoded = text::decode_text(right);
        let options = tree_diff::TreeOptions {
            ignore_comments: self.options.ignore_comments,
            ..tree_diff::TreeOptions::default()
        };
        let left_tree = match tree_diff::build_tree(&left_decoded.text, &language, options) {
            Ok(tree) => tree,
            Err(error) => {
                ctx.warn(format!(
                    "{}: tree diff failed ({error}); falling back to text diff",
                    display_label(label)
                ));
                return None;
            }
        };
        let right_tree = match tree_diff::build_tree(&right_decoded.text, &language, options) {
            Ok(tree) => tree,
            Err(error) => {
                ctx.warn(format!(
                    "{}: tree diff failed ({error}); falling back to text diff",
                    display_label(label)
                ));
                return None;
            }
        };
        let result = if self.options.mode == DiffMode::Graph {
            tree_diff::compare_trees_graph(
                language_name,
                &left_tree,
                &right_tree,
                self.options.max_hunks,
            )
        } else {
            tree_diff::compare_trees(
                language_name,
                &left_tree,
                &right_tree,
                self.options.max_hunks,
            )
        };
        let lossy = self.warn_lossy_decoding(label, &left_decoded, &right_decoded, ctx);
        ctx.summary.tree_added += result.added_nodes;
        ctx.summary.tree_removed += result.removed_nodes;
        ctx.summary.tree_modified += result.modified_nodes;
        ctx.summary.tree_moved += result.moved_nodes;
        let status = if result.added_nodes == 0
            && result.removed_nodes == 0
            && result.modified_nodes == 0
            && result.moved_nodes == 0
        {
            DiffStatus::Equal
        } else {
            DiffStatus::Different
        };
        let detail_truncated = (result.truncated && !self.hunk_cap_is_display_only()) || lossy;
        Some(mark_truncation(
            DiffNode::new(
                label,
                status,
                DiffBody::Tree(TreeDiff {
                    language: result.language,
                    added_nodes: result.added_nodes,
                    removed_nodes: result.removed_nodes,
                    modified_nodes: result.modified_nodes,
                    moved_nodes: result.moved_nodes,
                    chunks: result
                        .chunks
                        .into_iter()
                        .map(|chunk| TreeChunk {
                            tag: chunk.tag,
                            path: chunk.path,
                            text: chunk.text,
                            depth: chunk.depth,
                        })
                        .collect(),
                    truncated: result.truncated,
                }),
            ),
            false,
            detail_truncated,
        ))
    }

    /// Emits additive warnings for lossy text decoding and reports whether
    /// either side lost bytes. Callers can propagate the signal through the
    /// existing completeness flag without changing the report schema.
    fn warn_lossy_decoding(
        &self,
        label: &str,
        left: &text::DecodedText,
        right: &text::DecodedText,
        ctx: &mut Ctx,
    ) -> bool {
        let mut lossy = false;
        for (side, decoded) in [("left", left), ("right", right)] {
            if let Some(warning) = decoded.lossy_warning(side) {
                ctx.warn(format!("{}: {warning}", display_label(label)));
                lossy = true;
            }
        }
        lossy
    }

    fn compare_text_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        format: &str,
        kind: FileKind,
        ctx: &mut Ctx,
    ) -> DiffNode {
        // Valid UTF-8 is by far the common case and does not need an owned
        // decode copy of both files just to diff them. ASCII-heavy BOM-less
        // UTF-16 is also valid UTF-8 at the byte level (NUL high bytes), so
        // leave NUL-containing input to the shared text decoder.
        if !left.contains(&0)
            && !right.contains(&0)
            && let (Ok(left_text), Ok(right_text)) =
                (std::str::from_utf8(left), std::str::from_utf8(right))
        {
            return self.compare_text_strings(
                label, left_text, right_text, "UTF-8", "UTF-8", format, kind, ctx,
            );
        }
        let left_decoded = text::decode_text(left);
        let right_decoded = text::decode_text(right);
        let lossy = self.warn_lossy_decoding(label, &left_decoded, &right_decoded, ctx);
        let node = self.compare_text_strings(
            label,
            &left_decoded.text,
            &right_decoded.text,
            &left_decoded.encoding,
            &right_decoded.encoding,
            format,
            kind,
            ctx,
        );
        if lossy {
            let completeness = node
                .completeness
                .merge(ComparisonCompleteness::DetailTruncated);
            node.with_completeness(completeness)
        } else {
            node
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compare_text_strings(
        &self,
        label: &str,
        left_text: &str,
        right_text: &str,
        encoding_left: &str,
        encoding_right: &str,
        format: &str,
        kind: FileKind,
        ctx: &mut Ctx,
    ) -> DiffNode {
        if left_text == right_text {
            return equal_node(
                label,
                kind,
                &format!(
                    "{format} content is equal (encodings: {encoding_left} / {encoding_right})"
                ),
            );
        }

        let mut diff = text::compare_text_options(
            left_text,
            right_text,
            self.options.context,
            self.options.max_hunks,
            self.options.ignore_whitespace,
            self.options.ignore_case,
        );
        diff.format = format.to_string();
        diff.encoding_left = encoding_left.to_string();
        diff.encoding_right = encoding_right.to_string();
        self.finish_text_diff(label, diff, ctx)
    }

    fn compare_text_window(
        &self,
        label: &str,
        window: text_stream::TextWindow,
        ctx: &mut Ctx,
    ) -> DiffNode {
        let mut diff = text::compare_text_options(
            &window.left_middle,
            &window.right_middle,
            self.options.context,
            self.options.max_hunks,
            false,
            false,
        );
        diff.format = "text".to_string();
        diff.encoding_left = "UTF-8".to_string();
        diff.encoding_right = "UTF-8".to_string();
        diff.left_lines = window.left_lines;
        diff.right_lines = window.right_lines;
        diff.left_final_newline = window.left_final_newline;
        diff.right_final_newline = window.right_final_newline;
        diff.byte_difference_ratio = window.byte_difference_ratio;
        let offset = window.middle_start_line;
        for hunk in &mut diff.hunks {
            hunk.old_start += offset;
            hunk.new_start += offset;
            for line in &mut hunk.lines {
                if let Some(line_number) = line.old_lineno.as_mut() {
                    *line_number += offset;
                }
                if let Some(line_number) = line.new_lineno.as_mut() {
                    *line_number += offset;
                }
            }
        }
        self.finish_text_diff(label, diff, ctx)
    }

    fn finish_text_diff(&self, label: &str, diff: TextDiff, ctx: &mut Ctx) -> DiffNode {
        ctx.summary.lines_added += diff.added_lines;
        ctx.summary.lines_removed += diff.removed_lines;

        let status = if diff.added_lines == 0 && diff.removed_lines == 0 {
            DiffStatus::Equal
        } else {
            DiffStatus::Different
        };
        let detail_truncated = diff.truncated && !self.hunk_cap_is_display_only();
        mark_truncation(
            DiffNode::new(label, status, DiffBody::Text(diff)),
            false,
            detail_truncated,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn compare_structured_bytes(
        &self,
        label: &str,
        hint: &str,
        left: &[u8],
        right: &[u8],
        left_kind: FileKind,
        right_kind: FileKind,
        ctx: &mut Ctx,
    ) -> DiffNode {
        // Parsing both sides is independent and allocation-heavy for large JSON
        // trees; run them in parallel using the active comparison pool.

        let format = if left_kind == right_kind {
            structured_format(left_kind, hint)
        } else {
            format!(
                "{}+{}",
                structured::format_label(left_kind),
                structured::format_label(right_kind)
            )
        };
        if left_kind == FileKind::Json
            && right_kind == FileKind::Json
            && let Some(mut diff) = structured::try_compare_large_json_arrays(
                left,
                right,
                self.options.max_json_changes,
            )
        {
            diff.format = format.clone();
            ctx.summary.structured_changes += diff.changes.len();
            let status = if diff.changes.is_empty() {
                DiffStatus::Equal
            } else {
                DiffStatus::Different
            };
            let detail_truncated = diff.truncated && !self.structured_cap_is_display_only();
            return mark_truncation(
                DiffNode::new(label, status, DiffBody::Structured(diff)),
                false,
                detail_truncated,
            );
        }
        let tabular_max_rows = self.options.max_table_rows.saturating_mul(64).max(10_000);
        let left_budget = Some(ctx.budget.clone());
        let right_budget = Some(ctx.budget.clone());
        let (left_result, right_result) = crate::parallel::join(
            || {
                structured::parse_structured_with_budget(
                    left_kind,
                    left,
                    tabular_max_rows,
                    left_budget.clone(),
                )
            },
            || {
                structured::parse_structured_with_budget(
                    right_kind,
                    right,
                    tabular_max_rows,
                    right_budget.clone(),
                )
            },
        );
        match (left_result, right_result) {
            (Ok(left_value), Ok(right_value)) => {
                let rows_truncated = structured_rows_truncated(&left_value)
                    || structured_rows_truncated(&right_value);
                let openapi = structured::looks_like_openapi(&left_value)
                    && structured::looks_like_openapi(&right_value);
                let numeric_comparisons = crate::diff::model_diff::compare_model_numeric(
                    left_kind,
                    right_kind,
                    left,
                    right,
                    &left_value,
                    &right_value,
                );
                let mut left_value = left_value;
                let mut right_value = right_value;
                crate::diff::model_diff::strip_model_layout_fields(left_kind, &mut left_value);
                crate::diff::model_diff::strip_model_layout_fields(right_kind, &mut right_value);
                let mut diff = if openapi {
                    structured::compare_openapi(
                        &left_value,
                        &right_value,
                        self.options.max_json_changes,
                    )
                } else {
                    structured::compare_values(
                        &format,
                        &left_value,
                        &right_value,
                        self.options.max_json_changes,
                    )
                };
                diff.difference_ratio = structured_collection_ratio(
                    left_kind,
                    right_kind,
                    &left_value,
                    &right_value,
                    &diff,
                );
                diff.numeric_comparisons = numeric_comparisons;
                ctx.summary.structured_changes += diff.changes.len();
                let status = if diff.changes.is_empty() {
                    DiffStatus::Equal
                } else {
                    DiffStatus::Different
                };
                let detail_truncated = diff.truncated && !self.structured_cap_is_display_only();
                if rows_truncated {
                    ctx.warn(format!(
                        "{}: tabular row limit or expanded-byte budget reached; some rows were not compared",
                        display_label(label)
                    ));
                }
                mark_truncation(
                    DiffNode::new(label, status, DiffBody::Structured(diff)),
                    rows_truncated,
                    detail_truncated,
                )
            }
            (left_result, right_result) => {
                let both_failed = left_result.is_err() && right_result.is_err();
                let reason = left_result
                    .err()
                    .or_else(|| right_result.err())
                    .unwrap_or_default();
                if both_failed
                    && left_kind == FileKind::DotNetMetadata
                    && right_kind == FileKind::DotNetMetadata
                {
                    ctx.warn(format!(
                        "{}: invalid {format} ({reason}); falling back to executable diff",
                        display_label(label)
                    ));
                    self.compare_executable_bytes(label, left, right, ctx)
                } else if structured_fallback_is_binary(left_kind, left)
                    || structured_fallback_is_binary(right_kind, right)
                {
                    ctx.warn(format!(
                        "{}: invalid {format} ({reason}); falling back to binary diff",
                        display_label(label)
                    ));
                    self.compare_binary_bytes(label, left, right, ctx)
                } else {
                    ctx.warn(format!(
                        "{}: invalid {format} ({reason}); falling back to text diff",
                        display_label(label)
                    ));
                    self.compare_text_bytes(label, left, right, &format, left_kind, ctx)
                }
            }
        }
    }

    fn compare_sqlite_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        ctx: &mut Ctx,
    ) -> DiffNode {
        match (sqlite::parse_sqlite(left), sqlite::parse_sqlite(right)) {
            (Ok(left_value), Ok(right_value)) => {
                let diff = structured::compare_values(
                    "sqlite",
                    &left_value,
                    &right_value,
                    self.options.max_json_changes,
                );
                ctx.summary.structured_changes += diff.changes.len();
                let status = if diff.changes.is_empty() {
                    DiffStatus::Equal
                } else {
                    DiffStatus::Different
                };
                let detail_truncated = diff.truncated && !self.structured_cap_is_display_only();
                mark_truncation(
                    DiffNode::new(label, status, DiffBody::Structured(diff)),
                    false,
                    detail_truncated,
                )
            }
            (left_result, right_result) => {
                let reason = left_result
                    .err()
                    .or_else(|| right_result.err())
                    .unwrap_or_default();
                ctx.warn(format!(
                    "{}: invalid sqlite database ({reason}); falling back to binary diff",
                    display_label(label)
                ));
                self.compare_binary_bytes(label, left, right, ctx)
            }
        }
    }

    fn compare_executable_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        ctx: &mut Ctx,
    ) -> DiffNode {
        let (left_result, right_result) = if self.options.jobs > 1 {
            crate::parallel::join(
                || executable::parse_executable(left),
                || executable::parse_executable(right),
            )
        } else {
            (
                executable::parse_executable(left),
                executable::parse_executable(right),
            )
        };
        match (left_result, right_result) {
            (Ok(left_value), Ok(right_value)) => {
                let format = left_value
                    .get("format")
                    .and_then(|value| value.as_str())
                    .unwrap_or("executable")
                    .to_string();
                let mut diff = structured::compare_values(
                    &format,
                    &left_value,
                    &right_value,
                    self.options.max_json_changes,
                );
                if format != "mach-o-fat" {
                    add_executable_byte_changes(
                        &mut diff,
                        &left_value,
                        &right_value,
                        left,
                        right,
                        self.options.max_json_changes,
                    );
                }
                ctx.summary.structured_changes += diff.changes.len();
                let status = if diff.changes.is_empty() {
                    DiffStatus::Equal
                } else {
                    DiffStatus::Different
                };
                let detail_truncated = diff.truncated && !self.structured_cap_is_display_only();
                mark_truncation(
                    DiffNode::new(label, status, DiffBody::Structured(diff)),
                    false,
                    detail_truncated,
                )
            }
            (left_result, right_result) => {
                let reason = left_result
                    .err()
                    .or_else(|| right_result.err())
                    .unwrap_or_default();
                ctx.warn(format!(
                    "{}: invalid executable ({reason}); falling back to binary diff",
                    display_label(label)
                ));
                self.compare_binary_bytes(label, left, right, ctx)
            }
        }
    }

    fn compare_dex_bytes(&self, label: &str, left: &[u8], right: &[u8], ctx: &mut Ctx) -> DiffNode {
        let Some(decompile) = &self.options.decompile else {
            ctx.warn(format!(
                "{}: DEX decompilation requires --detail full or explicit decompile options; falling back to binary",
                display_label(label)
            ));
            return self.compare_binary_bytes(label, left, right, ctx);
        };
        if !decompile.allow_dex {
            ctx.warn(format!(
                "{}: DEX decompilation is disabled; falling back to binary",
                display_label(label)
            ));
            return self.compare_binary_bytes(label, left, right, ctx);
        }
        let mapping = match self.proguard_mapping() {
            Ok(mapping) => mapping,
            Err(error) => {
                ctx.warn(format!(
                    "{}: could not load ProGuard/R8 mapping: {error}",
                    display_label(label)
                ));
                None
            }
        };
        let generated = if decompile.ignore_dex_generated {
            crate::diff::dex::DexGeneratedClasses::Ignore
        } else if decompile.include_dex_generated {
            crate::diff::dex::DexGeneratedClasses::Include
        } else {
            crate::diff::dex::DexGeneratedClasses::Fold
        };
        let result = crate::panic_guard::catch_silent(|| {
            crate::diff::dex::compare_dex_with_options(
                left,
                right,
                self.options.context,
                self.options.max_hunks,
                mapping.as_deref(),
                crate::diff::dex::DexCompareOptions { generated },
            )
        });
        match result {
            Ok(Ok(diff)) => {
                ctx.summary.lines_added += diff.added_lines;
                ctx.summary.lines_removed += diff.removed_lines;
                let status = if diff.added_lines == 0 && diff.removed_lines == 0 {
                    DiffStatus::Equal
                } else {
                    DiffStatus::Different
                };
                let detail_truncated = diff.truncated;
                let node = DiffNode::new(label, status, DiffBody::Text(diff));
                mark_truncation(node, false, detail_truncated)
            }
            Ok(Err(reason)) => {
                ctx.warn(format!(
                    "{}: DEX decompilation failed ({reason}); falling back to binary",
                    display_label(label)
                ));
                self.compare_binary_bytes(label, left, right, ctx)
            }
            Err(()) => {
                ctx.warn(format!(
                    "{}: DEX decompilation panicked; falling back to binary",
                    display_label(label)
                ));
                self.compare_binary_bytes(label, left, right, ctx)
            }
        }
    }

    fn compare_font_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        ctx: &mut Ctx,
    ) -> DiffNode {
        match (font::parse_font(left), font::parse_font(right)) {
            (Ok(left_value), Ok(right_value)) => {
                let diff = structured::compare_values(
                    "font",
                    &left_value,
                    &right_value,
                    self.options.max_json_changes,
                );
                ctx.summary.structured_changes += diff.changes.len();
                let status = if diff.changes.is_empty() {
                    DiffStatus::Equal
                } else {
                    DiffStatus::Different
                };
                let detail_truncated = diff.truncated && !self.structured_cap_is_display_only();
                mark_truncation(
                    DiffNode::new(label, status, DiffBody::Structured(diff)),
                    false,
                    detail_truncated,
                )
            }
            (left_result, right_result) => {
                let reason = left_result
                    .err()
                    .or_else(|| right_result.err())
                    .unwrap_or_default();
                ctx.warn(format!(
                    "{}: invalid font ({reason}); falling back to binary diff",
                    display_label(label)
                ));
                self.compare_binary_bytes(label, left, right, ctx)
            }
        }
    }

    fn compare_notebook_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        ctx: &mut Ctx,
    ) -> DiffNode {
        match crate::diff::notebook::compare_notebooks(left, right, self.options.max_json_changes) {
            Ok(diff) => {
                ctx.summary.notebook_cells_added += diff.cells_added;
                ctx.summary.notebook_cells_removed += diff.cells_removed;
                ctx.summary.notebook_cells_changed += diff.changed_cells.len();
                ctx.summary.notebook_cells_moved += diff.cells_moved;
                let status = if diff.cells_added == 0
                    && diff.cells_removed == 0
                    && diff.cells_moved == 0
                    && diff.changed_cells.is_empty()
                {
                    DiffStatus::Equal
                } else {
                    DiffStatus::Different
                };
                let detail_truncated = diff.truncated && !self.structured_cap_is_display_only();
                mark_truncation(
                    DiffNode::new(label, status, DiffBody::Notebook(diff)),
                    false,
                    detail_truncated,
                )
            }
            Err(error) => {
                ctx.warn(format!(
                    "{}: invalid notebook ({error}); falling back to text diff",
                    display_label(label)
                ));
                self.compare_text_bytes(label, left, right, "notebook", FileKind::Notebook, ctx)
            }
        }
    }

    fn compare_table_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        hint: &str,
        ctx: &mut Ctx,
    ) -> DiffNode {
        let format = if hint.to_ascii_lowercase().ends_with(".tsv") {
            "tsv"
        } else {
            "csv"
        };
        let analysis_limit = self.options.max_table_rows;
        let table_limit = self
            .options
            .concise_limit
            .map(|limit| limit.min(analysis_limit))
            .unwrap_or(analysis_limit);
        let display_only = self
            .options
            .concise_limit
            .is_some_and(|limit| limit < analysis_limit);
        match table::compare_tables_with_options(
            left,
            right,
            format,
            &table::TableCompareOptions {
                key_column: self.options.key_column.as_deref(),
                ignore_columns: &self.options.ignore_columns,
                numeric_tolerance: self.options.numeric_tolerance,
            },
            table_limit,
        ) {
            Ok(diff) => {
                let rows_added = diff
                    .rows
                    .iter()
                    .filter(|row| row.kind == RowChangeKind::Added)
                    .count();
                let rows_removed = diff
                    .rows
                    .iter()
                    .filter(|row| row.kind == RowChangeKind::Removed)
                    .count();
                let rows_changed = diff
                    .rows
                    .iter()
                    .filter(|row| matches!(row.kind, RowChangeKind::Changed | RowChangeKind::Moved))
                    .count();
                let cells_changed: usize = diff.rows.iter().map(|row| row.cells.len()).sum();
                ctx.summary.table_rows_added += rows_added;
                ctx.summary.table_rows_removed += rows_removed;
                ctx.summary.table_rows_changed += rows_changed;
                ctx.summary.table_cells_changed += cells_changed;
                if diff.key_missing {
                    ctx.warn(format!(
                        "{}: key column {:?} was not found on both sides; using fallback row alignment",
                        display_label(label),
                        self.options.key_column.as_deref().unwrap_or_default()
                    ));
                }
                if let Some(key) = &diff.implicit_key {
                    ctx.warn(format!(
                        "{}: inferred unique column {key:?} for row alignment; pass --key to override",
                        display_label(label)
                    ));
                }
                if !diff.duplicate_keys.is_empty() {
                    let shown = diff
                        .duplicate_keys
                        .iter()
                        .take(10)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ");
                    ctx.warn(format!(
                        "{}: duplicate key value(s) in {}: {shown}; occurrences are compared separately",
                        display_label(label),
                        self.options
                            .key_column
                            .as_deref()
                            .unwrap_or("the key column"),
                    ));
                }
                if diff.input_truncated {
                    ctx.warn(format!(
                        "{}: input row cap reached; only the first {} rows were parsed",
                        display_label(label),
                        self.options.max_table_rows.saturating_mul(64).max(10_000)
                    ));
                }
                if diff.truncated && !display_only {
                    ctx.warn(format!(
                        "{}: table change limit ({}) reached; some rows were not reported",
                        display_label(label),
                        self.options.max_table_rows
                    ));
                }

                let input_truncated = diff.input_truncated;
                let detail_truncated = diff.truncated && !display_only;
                let status = if diff.rows.is_empty()
                    && diff.columns_added.is_empty()
                    && diff.columns_removed.is_empty()
                    && diff.columns_moved.is_empty()
                {
                    DiffStatus::Equal
                } else {
                    DiffStatus::Different
                };
                mark_truncation(
                    DiffNode::new(label, status, DiffBody::Table(diff)),
                    input_truncated,
                    detail_truncated,
                )
            }
            Err(error) => {
                ctx.warn(format!(
                    "{}: could not parse table ({error}); falling back to text diff",
                    display_label(label)
                ));
                self.compare_text_bytes(label, left, right, format, FileKind::Csv, ctx)
            }
        }
    }

    fn compare_workbook_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        hint: &str,
        ctx: &mut Ctx,
    ) -> DiffNode {
        let format = spreadsheet_format(hint);
        let analysis_limit = self.options.max_workbook_cells;
        let workbook_limit = self
            .options
            .concise_limit
            .map(|limit| limit.min(analysis_limit))
            .unwrap_or(analysis_limit);
        let display_only = self
            .options
            .concise_limit
            .is_some_and(|limit| limit < analysis_limit);
        match workbook::compare_workbooks_with_budget(
            left,
            right,
            format,
            workbook_limit,
            self.options.compare_formulas,
            &self.options.ignore_columns,
            ctx.budget.clone(),
            self.options.max_file_bytes,
        ) {
            Ok(diff) => {
                let cells_changed: usize = diff.sheets.iter().map(|sheet| sheet.cells.len()).sum();
                ctx.summary.workbook_cells_changed += cells_changed;
                if !diff.sheets_moved.is_empty() {
                    ctx.warn(format!(
                        "{}: worksheet order changed for {} sheet(s)",
                        display_label(label),
                        diff.sheets_moved.len()
                    ));
                }
                if diff.input_truncated {
                    ctx.warn(format!(
                        "{}: worksheet range exceeds the safe input limit; large sparse sheets were skipped",
                        display_label(label)
                    ));
                }
                if diff.truncated && !display_only {
                    ctx.warn(format!(
                        "{}: workbook change limit ({}) reached; some cells were not reported",
                        display_label(label),
                        self.options.max_workbook_cells
                    ));
                }
                let input_truncated = diff.input_truncated;
                let detail_truncated = diff.truncated && !display_only;
                let hidden_changed = diff.sheets.iter().any(|sheet| {
                    sheet.left_hidden != sheet.right_hidden
                        || !sheet.rows_moved.is_empty()
                        || !sheet.columns_moved.is_empty()
                        || !sheet.merges_added.is_empty()
                        || !sheet.merges_removed.is_empty()
                        || !sheet.hidden_dimensions.is_empty()
                        || !sheet.drawings_added.is_empty()
                        || !sheet.drawings_removed.is_empty()
                        || !sheet.chart_changes.is_empty()
                        || !sheet.conditional_formats_added.is_empty()
                        || !sheet.conditional_formats_removed.is_empty()
                });
                let status = if diff.sheets_added.is_empty()
                    && diff.sheets_removed.is_empty()
                    && diff.sheets_moved.is_empty()
                    && diff.sheets_renamed.is_empty()
                    && diff.defined_names.is_empty()
                    && !hidden_changed
                    && cells_changed == 0
                {
                    DiffStatus::Equal
                } else {
                    DiffStatus::Different
                };
                mark_truncation(
                    DiffNode::new(label, status, DiffBody::Workbook(diff)),
                    input_truncated,
                    detail_truncated,
                )
            }
            Err(error) => {
                if let Some(node) = budget_error_node(label, &error, ctx) {
                    return node;
                }
                ctx.warn(format!(
                    "{}: could not read workbook ({error}); falling back to binary",
                    display_label(label)
                ));
                self.compare_binary_bytes(label, left, right, ctx)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compare_document_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        kind: FileKind,
        left_kind: FileKind,
        right_kind: FileKind,
        ctx: &mut Ctx,
    ) -> DiffNode {
        if kind == FileKind::DocumentCross {
            match documents::compare_mixed_documents_with_budget(
                left_kind,
                left,
                right_kind,
                right,
                self.options.max_doc_blocks,
                self.options.max_table_rows,
                ctx.budget.clone(),
                self.options.max_file_bytes,
            ) {
                Ok(diff) => {
                    if diff.input_truncated {
                        ctx.warn(format!(
                            "{}: some document parts could not be compared",
                            display_label(label)
                        ));
                    }
                    let status = document_status(&diff);
                    let truncated = diff.input_truncated || diff.truncated;
                    return mark_truncation(
                        DiffNode::new(label, status, DiffBody::Document(diff)),
                        truncated,
                        false,
                    );
                }
                Err(error) => {
                    if let Some(node) = budget_error_node(label, &error, ctx) {
                        return node;
                    }
                }
            }
            let left_text = extract_document_text(left_kind, left);
            let right_text = extract_document_text(right_kind, right);
            match (left_text, right_text) {
                (Ok(left_text), Ok(right_text))
                    if !left_text.trim().is_empty() || !right_text.trim().is_empty() =>
                {
                    let format = format!("{}-to-{}", left_kind.label(), right_kind.label());
                    return self.compare_text_strings(
                        label,
                        &left_text,
                        &right_text,
                        "extracted text",
                        "extracted text",
                        &format,
                        FileKind::Text,
                        ctx,
                    );
                }
                _ => {
                    ctx.warn(format!(
                        "{}: could not extract cross-format document text; falling back to binary",
                        display_label(label)
                    ));
                    return self.compare_binary_bytes(label, left, right, ctx);
                }
            }
        }
        if kind == FileKind::Docx {
            let block_limit = self
                .options
                .concise_limit
                .map(|limit| limit.min(self.options.max_doc_blocks))
                .unwrap_or(self.options.max_doc_blocks);
            let table_limit = self
                .options
                .concise_limit
                .map(|limit| limit.min(self.options.max_table_rows))
                .unwrap_or(self.options.max_table_rows);
            let display_only = self.options.concise_limit.is_some_and(|limit| {
                limit < self.options.max_doc_blocks || limit < self.options.max_table_rows
            });
            match documents::compare_docx_documents_with_budget(
                left,
                right,
                block_limit,
                table_limit,
                ctx.budget.clone(),
                self.options.max_file_bytes,
            ) {
                Ok(diff)
                    if !diff.blocks.is_empty()
                        || !diff.tables.is_empty()
                        || !diff.media.is_empty()
                        || diff.truncated
                        || diff.input_truncated =>
                {
                    if diff.truncated && !display_only {
                        ctx.warn(format!(
                            "{}: document block limit ({}) reached; some blocks were not compared",
                            display_label(label),
                            self.options.max_doc_blocks
                        ));
                    }
                    if diff.input_truncated {
                        ctx.warn(format!(
                            "{}: some document parts could not be compared",
                            display_label(label)
                        ));
                    }
                    let status = document_status(&diff);
                    let truncated = diff.input_truncated || (diff.truncated && !display_only);
                    return complete_unless(
                        DiffNode::new(label, status, DiffBody::Document(diff)),
                        truncated,
                    );
                }
                Ok(_) => ctx.warn(format!(
                    "{}: DOCX has no comparable blocks; falling back to extracted text",
                    display_label(label)
                )),
                Err(error) => {
                    if let Some(node) = budget_error_node(label, &error, ctx) {
                        return node;
                    }
                    ctx.warn(format!(
                        "{}: could not parse DOCX structure ({error}); falling back to extracted text",
                        display_label(label)
                    ));
                }
            }
        }
        if kind == FileKind::Pptx {
            let slide_limit = self
                .options
                .concise_limit
                .map(|limit| limit.min(self.options.max_slides))
                .unwrap_or(self.options.max_slides);
            let table_limit = self
                .options
                .concise_limit
                .map(|limit| limit.min(self.options.max_table_rows))
                .unwrap_or(self.options.max_table_rows);
            let display_only = self.options.concise_limit.is_some_and(|limit| {
                limit < self.options.max_slides || limit < self.options.max_table_rows
            });
            match documents::compare_pptx_documents_with_budget(
                left,
                right,
                slide_limit,
                table_limit,
                ctx.budget.clone(),
                self.options.max_file_bytes,
            ) {
                Ok(diff) => {
                    if diff.truncated && !display_only {
                        ctx.warn(format!(
                            "{}: slide limit ({}) reached; some slides were not compared",
                            display_label(label),
                            self.options.max_slides
                        ));
                    }
                    if diff.input_truncated {
                        ctx.warn(format!(
                            "{}: some slide media could not be compared",
                            display_label(label)
                        ));
                    }
                    let status = if diff.slides.is_empty() {
                        DiffStatus::Equal
                    } else {
                        DiffStatus::Different
                    };
                    let truncated = diff.input_truncated || (diff.truncated && !display_only);
                    return complete_unless(
                        DiffNode::new(label, status, DiffBody::Presentation(diff)),
                        truncated,
                    );
                }
                Err(error) => {
                    if let Some(node) = budget_error_node(label, &error, ctx) {
                        return node;
                    }
                    ctx.warn(format!(
                        "{}: could not parse PPTX structure ({error}); falling back to extracted text",
                        display_label(label)
                    ));
                }
            }
        }

        if matches!(kind, FileKind::Odt | FileKind::Odp) {
            let block_limit = self
                .options
                .concise_limit
                .map(|limit| limit.min(self.options.max_doc_blocks))
                .unwrap_or(self.options.max_doc_blocks);
            let table_limit = self
                .options
                .concise_limit
                .map(|limit| limit.min(self.options.max_table_rows))
                .unwrap_or(self.options.max_table_rows);
            let display_only = self.options.concise_limit.is_some_and(|limit| {
                limit < self.options.max_doc_blocks || limit < self.options.max_table_rows
            });
            match documents::compare_odf_documents_with_budget(
                left,
                right,
                kind.label(),
                block_limit,
                table_limit,
                ctx.budget.clone(),
                self.options.max_file_bytes,
            ) {
                Ok(diff) => {
                    if diff.truncated && !display_only {
                        ctx.warn(format!(
                            "{}: document block limit ({}) reached; some blocks were not compared",
                            display_label(label),
                            self.options.max_doc_blocks
                        ));
                    }
                    if diff.input_truncated {
                        ctx.warn(format!(
                            "{}: some document parts could not be compared",
                            display_label(label)
                        ));
                    }
                    let status = document_status(&diff);
                    let truncated = diff.input_truncated || (diff.truncated && !display_only);
                    return complete_unless(
                        DiffNode::new(label, status, DiffBody::Document(diff)),
                        truncated,
                    );
                }
                Err(error) => {
                    if let Some(node) = budget_error_node(label, &error, ctx) {
                        return node;
                    }
                    ctx.warn(format!(
                        "{}: could not parse {} structure ({error}); falling back to extracted text",
                        display_label(label),
                        kind.label()
                    ));
                }
            }
        }

        if kind == FileKind::Pdf {
            match documents::compare_pdf_documents(left, right) {
                Ok(diff) => {
                    let status = document_status(&diff);
                    return DiffNode::new(label, status, DiffBody::Document(diff));
                }
                Err(error) => ctx.warn(format!(
                    "{}: could not parse PDF pages ({error}); falling back to extracted text",
                    display_label(label)
                )),
            }
        }
        if kind == FileKind::Ofd {
            let block_limit = self
                .options
                .concise_limit
                .map(|limit| limit.min(self.options.max_doc_blocks))
                .unwrap_or(self.options.max_doc_blocks);
            let display_only = self
                .options
                .concise_limit
                .is_some_and(|limit| limit < self.options.max_doc_blocks);
            match documents::compare_ofd_documents_with_budget(
                left,
                right,
                block_limit,
                ctx.budget.clone(),
                self.options.max_file_bytes,
            ) {
                Ok(diff) => {
                    if diff.truncated && !display_only {
                        ctx.warn(format!(
                            "{}: document block limit ({}) reached; some blocks were not compared",
                            display_label(label),
                            self.options.max_doc_blocks
                        ));
                    }
                    if diff.input_truncated {
                        ctx.warn(format!(
                            "{}: some document parts could not be compared",
                            display_label(label)
                        ));
                    }
                    let status = document_status(&diff);
                    let truncated = diff.input_truncated || (diff.truncated && !display_only);
                    return complete_unless(
                        DiffNode::new(label, status, DiffBody::Document(diff)),
                        truncated,
                    );
                }
                Err(error) => {
                    if let Some(node) = budget_error_node(label, &error, ctx) {
                        return node;
                    }
                    ctx.warn(format!(
                        "{}: could not parse OFD pages ({error}); falling back to extracted text",
                        display_label(label)
                    ))
                }
            }
        }

        let (format, left_text, right_text) = match kind {
            FileKind::Pdf => (
                "pdf",
                documents::extract_pdf_text(left),
                documents::extract_pdf_text(right),
            ),
            FileKind::Ofd => (
                "ofd",
                documents::extract_ofd_text(left),
                documents::extract_ofd_text(right),
            ),
            FileKind::Docx => (
                "docx",
                documents::extract_docx_text(left),
                documents::extract_docx_text(right),
            ),
            FileKind::Pptx => (
                "pptx",
                documents::extract_pptx_text(left),
                documents::extract_pptx_text(right),
            ),
            FileKind::Odt => (
                "odt",
                documents_extra::extract_odt_text(left),
                documents_extra::extract_odt_text(right),
            ),
            FileKind::Odp => (
                "odp",
                documents_extra::extract_odp_text(left),
                documents_extra::extract_odp_text(right),
            ),
            // Defensive fallback: a future document kind must never panic just
            // because structure and text extraction both failed.
            _ => {
                ctx.warn(format!(
                    "{}: no text extractor for {}; falling back to binary",
                    display_label(label),
                    kind.label()
                ));
                return self.compare_binary_bytes(label, left, right, ctx);
            }
        };

        match (left_text, right_text) {
            (Ok(left_text), Ok(right_text))
                if !left_text.trim().is_empty() || !right_text.trim().is_empty() =>
            {
                self.compare_text_strings(
                    label,
                    &left_text,
                    &right_text,
                    "extracted text",
                    "extracted text",
                    format,
                    kind,
                    ctx,
                )
            }
            (Ok(_), Ok(_)) => {
                ctx.warn(format!(
                    "{}: no extractable text in {format}; falling back to binary",
                    display_label(label)
                ));
                self.compare_binary_bytes(label, left, right, ctx)
            }
            (left_result, right_result) => {
                let reason = left_result
                    .err()
                    .or_else(|| right_result.err())
                    .unwrap_or_default();
                ctx.warn(format!(
                    "{}: could not extract {format} text ({reason}); falling back to binary",
                    display_label(label)
                ));
                self.compare_binary_bytes(label, left, right, ctx)
            }
        }
    }

    fn compare_image_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        ctx: &mut Ctx,
    ) -> DiffNode {
        if let Some(ocr_options) = &self.options.ocr {
            match (
                crate::ocr::ocr_image_bytes(left, ocr_options),
                crate::ocr::ocr_image_bytes(right, ocr_options),
            ) {
                (Ok(left_text), Ok(right_text))
                    if !left_text.trim().is_empty() || !right_text.trim().is_empty() =>
                {
                    ctx.warn(format!(
                        "{}: compared OCR text from Tesseract ({})",
                        display_label(label),
                        ocr_options.language
                    ));
                    let node = self.compare_text_strings(
                        label,
                        &left_text,
                        &right_text,
                        "tesseract",
                        "tesseract",
                        "ocr",
                        FileKind::Image,
                        ctx,
                    );
                    if node.status == DiffStatus::Equal {
                        ctx.warn(format!(
                            "{}: OCR text is equal; visual differences may still exist",
                            display_label(label)
                        ));
                    }
                    return node;
                }
                (Ok(_), Ok(_)) => {
                    ctx.warn(format!(
                        "{}: OCR produced no text; falling back to pixel diff",
                        display_label(label)
                    ));
                }
                (left_result, right_result) => {
                    let error = left_result
                        .err()
                        .or_else(|| right_result.err())
                        .map(|error| error.to_string())
                        .unwrap_or_default();
                    ctx.warn(format!(
                        "{}: OCR failed ({error}); falling back to pixel diff",
                        display_label(label)
                    ));
                }
            }
        }
        match (decode_image_bounded(left), decode_image_bounded(right)) {
            (Ok(left_image), Ok(right_image)) => {
                let mut diff = image_diff::compare_images(
                    &left_image,
                    &right_image,
                    self.options.image_threshold,
                );
                drop(left_image);
                drop(right_image);
                attach_image_metadata(&mut diff, left, right);
                if let Some(animation) = crate::diff::image_animation::compare_animations(
                    left,
                    right,
                    self.options.image_threshold,
                ) {
                    diff.animation = Some(animation);
                }
                let animation_changed = diff
                    .animation
                    .as_ref()
                    .is_some_and(crate::diff::image_animation::animation_has_differences);
                let animation_truncated = diff
                    .animation
                    .as_ref()
                    .is_some_and(|animation| animation.truncated);
                let status =
                    if diff.differing_pixels == 0 && diff.metadata.is_empty() && !animation_changed
                    {
                        DiffStatus::Equal
                    } else {
                        DiffStatus::Different
                    };
                let detail_truncated = diff.regions_truncated;
                mark_truncation(
                    DiffNode::new(label, status, DiffBody::Image(diff)),
                    animation_truncated,
                    detail_truncated,
                )
            }
            (left_result, right_result) => {
                if let Some(node) = self.compare_image_metadata_only(label, left, right, ctx) {
                    return node;
                }
                let reason = left_result
                    .err()
                    .or_else(|| right_result.err())
                    .unwrap_or_else(|| "unsupported image".to_string());
                ctx.warn(format!(
                    "{}: could not decode image ({reason}); falling back to binary",
                    display_label(label)
                ));
                self.compare_binary_bytes(label, left, right, ctx)
            }
        }
    }

    /// AVIF/HEIC/HEIF have no pixel decoder in the standard dependency set.
    /// Compare their parsed ISOBMFF metadata (including payload digests) so
    /// structural changes remain visible instead of falling back to raw bytes.
    fn compare_image_metadata_only(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        ctx: &mut Ctx,
    ) -> Option<DiffNode> {
        let left_meta = crate::diff::image_meta::inspect_image(left).ok()?;
        let right_meta = crate::diff::image_meta::inspect_image(right).ok()?;
        let format_of = |meta: &serde_json::Value| {
            meta.get("format")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let left_format = format_of(&left_meta);
        let right_format = format_of(&right_meta);
        let is_isobmff_image = |format: &str| matches!(format, "avif" | "heic" | "heif");
        if !is_isobmff_image(&left_format) || !is_isobmff_image(&right_format) {
            return None;
        }
        let dimension = |meta: &serde_json::Value, key: &str| {
            meta.get(key)
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(0)
        };
        let mut diff = ImageDiff {
            left_width: dimension(&left_meta, "width"),
            left_height: dimension(&left_meta, "height"),
            right_width: dimension(&right_meta, "width"),
            right_height: dimension(&right_meta, "height"),
            differing_pixels: 0,
            total_pixels: 0,
            diff_ratio: 0.0,
            max_channel_delta: 0,
            bounding_box: None,
            regions: Vec::new(),
            regions_truncated: false,
            metadata: Vec::new(),
            metadata_only: true,
            animation: None,
        };
        if let (Some(left_map), Some(right_map)) = (left_meta.as_object(), right_meta.as_object()) {
            append_image_metadata_changes(&mut diff, left_map, right_map);
        }
        ctx.warn(format!(
            "{}: pixel decoding unavailable for {}; compared container metadata only",
            display_label(label),
            left_format
        ));
        let status = if diff.left_width == diff.right_width
            && diff.left_height == diff.right_height
            && diff.metadata.is_empty()
        {
            DiffStatus::Equal
        } else {
            DiffStatus::Different
        };
        Some(mark_truncation(
            DiffNode::new(label, status, DiffBody::Image(diff)),
            false,
            false,
        ))
    }

    fn compare_arsc_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let (left_result, right_result) =
            crate::parallel::join(|| arsc::parse(left), || arsc::parse(right));
        match (left_result, right_result) {
            (Ok(left), Ok(right)) => {
                let diff = structured::compare_values(
                    "arsc",
                    &left,
                    &right,
                    self.options.max_json_changes,
                );
                let status = if diff.changes.is_empty() {
                    DiffStatus::Equal
                } else {
                    DiffStatus::Different
                };
                let detail_truncated = diff.truncated && !self.structured_cap_is_display_only();
                Ok(mark_truncation(
                    DiffNode::new(label, status, DiffBody::Structured(diff)),
                    false,
                    detail_truncated,
                ))
            }
            (left_result, right_result) => {
                let reason = left_result
                    .err()
                    .or_else(|| right_result.err())
                    .unwrap_or_default();
                ctx.warn(format!(
                    "{}: could not parse resources.arsc ({reason}); falling back to binary",
                    display_label(label)
                ));
                Ok(self.compare_binary_bytes(label, left, right, ctx))
            }
        }
    }

    fn compare_binary_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        ctx: &mut Ctx,
    ) -> DiffNode {
        let diff = binary::compare_binary(left, right, self.options.max_rows);
        ctx.summary.bytes_differing += diff.differing_bytes;
        let status = if diff.differing_bytes == 0 {
            DiffStatus::Equal
        } else {
            DiffStatus::Different
        };
        let detail_truncated = diff.truncated;
        mark_truncation(
            DiffNode::new(label, status, DiffBody::Binary(diff)),
            false,
            detail_truncated,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn compare_binary_files_lazy(
        &self,
        label: &str,
        left: &Path,
        right: &Path,
        left_len: u64,
        right_len: u64,
        kind: FileKind,
        ctx: &mut Ctx,
    ) -> Result<Option<DiffNode>> {
        let Some(diff) =
            binary::compare_binary_files(left, right, left_len, right_len, self.options.max_rows)?
        else {
            return Ok(None);
        };
        if kind == FileKind::Office {
            ctx.warn(format!(
                "{}: legacy Office format diff is not implemented; falling back to binary",
                display_label(label)
            ));
        }
        ctx.summary.bytes_differing += diff.differing_bytes;
        let status = if diff.differing_bytes == 0 {
            DiffStatus::Equal
        } else {
            DiffStatus::Different
        };
        let detail_truncated = diff.truncated;
        Ok(Some(mark_truncation(
            DiffNode::new(label, status, DiffBody::Binary(diff)),
            false,
            detail_truncated,
        )))
    }

    fn compare_entry_sets<F, K>(
        &self,
        label: &str,
        keys: Vec<K>,
        limit: usize,
        kind: &str,
        ctx: &mut Ctx,
        compare_one: F,
    ) -> Result<EntryComparison>
    where
        F: Fn(&str, &mut Ctx) -> Result<DiffNode> + Sync + Send,
        K: AsRef<str> + Sync + Send,
    {
        let total_entries = keys.len();
        let truncated = total_entries > limit;
        let mut keys = keys;
        keys.truncate(limit);
        if truncated {
            let skipped = if kind == "directory" {
                "files"
            } else {
                "entries"
            };
            ctx.warn(format!(
                "{}: {} entry limit ({}) reached; some {} were skipped",
                display_label(label),
                kind,
                limit,
                skipped
            ));
        }
        if let Some(progress) = &self.progress
            && progress.enabled()
        {
            progress.add_total(keys.len());
            progress.set_message(&format!("Comparing {}", display_label(label)));
        }
        let display = display_label(label).to_string();
        let excludes = ctx.excludes.clone();
        let budget = ctx.budget.clone();
        let process = |key: &K| {
            let key = key.as_ref();
            let mut local = Ctx::child(excludes.clone(), budget.clone());
            let node = match crate::panic_guard::catch_silent(|| compare_one(key, &mut local)) {
                Ok(result) => result,
                Err(()) => {
                    local = Ctx::child(excludes.clone(), budget.clone());
                    local.warn(format!(
                        "{display}: {key}: comparison panicked; entry marked unsupported"
                    ));
                    local.summary.files_compared += 1;
                    local.summary.files_changed += 1;
                    Ok(DiffNode::new(
                        key,
                        DiffStatus::Unsupported,
                        DiffBody::Unsupported(UnsupportedInfo {
                            note: "internal comparison error; entry could not be compared"
                                .to_string(),
                        }),
                    )
                    .with_completeness(ComparisonCompleteness::Truncated))
                }
            };
            if let Some(progress) = &self.progress
                && progress.enabled()
            {
                progress.inc(&format!("{display}: {key}"));
            }
            (node, local)
        };
        // Bounded scheduler: aggregate finished entries chunk by chunk instead
        // of collecting every result first, so only a bounded number of nodes
        // and worker contexts is resident at any time. Chunks are processed in
        // key order, keeping the report deterministic.
        let chunk_size = self.options.jobs.max(1).saturating_mul(64).max(1);
        let mut entries = Vec::with_capacity(keys.len());
        for chunk in keys.chunks(chunk_size) {
            let results: Vec<(Result<DiffNode>, Ctx)> = if self.options.jobs == 1 {
                chunk.iter().map(process).collect()
            } else {
                crate::parallel::run(|| chunk.par_iter().map(process).collect())
            };
            for (result, local) in results {
                ctx.merge(local);
                entries.push(result?);
            }
        }
        Ok(EntryComparison {
            entries,
            total_entries,
            truncated,
        })
    }

    fn compare_directories(
        &self,
        left: &Path,
        right: &Path,
        label: &str,
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let (left_walk, right_walk) = if self.options.jobs > 1 {
            let mut left_local = Ctx::child(ctx.excludes.clone(), ctx.budget.clone());
            let mut right_local = Ctx::child(ctx.excludes.clone(), ctx.budget.clone());
            let (left_walk, right_walk) = crate::parallel::join(
                || self.collect_files(left, &mut left_local),
                || self.collect_files(right, &mut right_local),
            );
            ctx.merge(left_local);
            ctx.merge(right_local);
            (left_walk?, right_walk?)
        } else {
            (
                self.collect_files(left, ctx)?,
                self.collect_files(right, ctx)?,
            )
        };
        if left_walk.scan_truncated || right_walk.scan_truncated {
            ctx.warn(format!(
                "{}: directory entry limit ({}) reached; the scan stopped and the rest was not scanned",
                display_label(label),
                self.options.max_dir_entries
            ));
        }
        let left_files = &left_walk.files;
        let right_files = &right_walk.files;

        // Directories at the depth limit were not scanned. They are reported
        // as a single unsupported node each, like an archive at the limit,
        // instead of silently disappearing from the report.
        let unscanned: BTreeSet<String> = left_walk
            .unscanned
            .iter()
            .chain(right_walk.unscanned.iter())
            .cloned()
            .collect();

        // Empty directories do not appear in either file map. Compare their
        // presence (and emptiness) explicitly so removing an empty folder is
        // not reported as EQUAL.
        let mut dir_extras: BTreeMap<String, DirExtra> = BTreeMap::new();
        for key in left_walk.dirs.keys().chain(right_walk.dirs.keys()) {
            if left_files.contains_key(key)
                || right_files.contains_key(key)
                || unscanned.contains(key)
            {
                continue;
            }
            let in_left = left_walk.dirs.contains_key(key);
            let in_right = right_walk.dirs.contains_key(key);
            let left_empty = left_walk.dirs.get(key).copied().unwrap_or(false);
            let right_empty = right_walk.dirs.get(key).copied().unwrap_or(false);
            match (in_left, in_right) {
                (true, true) if left_empty != right_empty => {
                    dir_extras.insert(key.clone(), DirExtra::EmptyMismatch);
                }
                (true, false) if left_empty => {
                    dir_extras.insert(key.clone(), DirExtra::LeftEmpty);
                }
                (false, true) if right_empty => {
                    dir_extras.insert(key.clone(), DirExtra::RightEmpty);
                }
                _ => {}
            }
        }

        let left_only: Vec<String> = left_files
            .keys()
            .filter(|key| !right_files.contains_key(*key))
            .cloned()
            .collect();
        let right_only: Vec<String> = right_files
            .keys()
            .filter(|key| !left_files.contains_key(*key))
            .cloned()
            .collect();
        let renames =
            detect_directory_renames(&self.gate, &left_only, &right_only, left_files, right_files);
        let renamed_right: BTreeSet<&str> = renames.values().map(String::as_str).collect();
        let mut keys: Vec<&str> = merged_key_refs(left_files, right_files);
        keys.retain(|key| !renamed_right.contains(*key));
        keys.extend(unscanned.iter().map(String::as_str));
        keys.extend(dir_extras.keys().map(String::as_str));
        keys.sort_unstable();
        keys.dedup();
        let comparison = self.compare_entry_sets(
            label,
            keys,
            self.options.max_dir_entries,
            "directory",
            ctx,
            |key, local| {
                if let Some(extra) = dir_extras.get(key) {
                    return match extra {
                        DirExtra::LeftEmpty => {
                            local.summary.files_removed += 1;
                            Ok(DiffNode::new(
                                key,
                                DiffStatus::Different,
                                DiffBody::OneSided(OneSidedInfo {
                                    side: PresenceSide::LeftOnly,
                                    kind: FileKind::Directory,
                                    size: 0,
                                }),
                            ))
                        }
                        DirExtra::RightEmpty => {
                            local.summary.files_added += 1;
                            Ok(DiffNode::new(
                                key,
                                DiffStatus::Different,
                                DiffBody::OneSided(OneSidedInfo {
                                    side: PresenceSide::RightOnly,
                                    kind: FileKind::Directory,
                                    size: 0,
                                }),
                            ))
                        }
                        DirExtra::EmptyMismatch => {
                            local.summary.files_changed += 1;
                            Ok(DiffNode::new(
                                key,
                                DiffStatus::Different,
                                DiffBody::Unsupported(UnsupportedInfo {
                                    note: "directory is empty on only one side".to_string(),
                                }),
                            ))
                        }
                    };
                }
                if unscanned.contains(key) {
                    let in_left = left_walk.unscanned.iter().any(|candidate| candidate == key);
                    let in_right = right_walk
                        .unscanned
                        .iter()
                        .any(|candidate| candidate == key);
                    return match (in_left, in_right) {
                        (true, true) => {
                            local.summary.files_compared += 1;
                            Ok(depth_limit_node(key, "directory depth limit reached"))
                        }
                        (true, false) => {
                            local.summary.files_removed += 1;
                            Ok(DiffNode::new(
                                key,
                                DiffStatus::Different,
                                DiffBody::OneSided(OneSidedInfo {
                                    side: PresenceSide::LeftOnly,
                                    kind: FileKind::Directory,
                                    size: 0,
                                }),
                            ))
                        }
                        (false, true) => {
                            local.summary.files_added += 1;
                            Ok(DiffNode::new(
                                key,
                                DiffStatus::Different,
                                DiffBody::OneSided(OneSidedInfo {
                                    side: PresenceSide::RightOnly,
                                    kind: FileKind::Directory,
                                    size: 0,
                                }),
                            ))
                        }
                        (false, false) => Ok(DiffNode::new(
                            key,
                            DiffStatus::Equal,
                            DiffBody::Equal(EqualInfo {
                                kind: FileKind::Unknown,
                                note: "missing on both sides".to_string(),
                            }),
                        )),
                    };
                }
                let right_path = right_files.get(key).or_else(|| {
                    renames
                        .get(key)
                        .and_then(|renamed| right_files.get(renamed))
                });
                match (left_files.get(key), right_path) {
                    (Some(left_path), Some(right_path)) => {
                        let mut node = match self.compare_small_regular_files(
                            left_path,
                            right_path,
                            key,
                            depth + 1,
                            local,
                        )? {
                            Some(node) => node,
                            None => {
                                self.compare_paths(left_path, right_path, key, depth + 1, local)?
                            }
                        };
                        let was_equal = node.status == DiffStatus::Equal;
                        if let Some(renamed) = renames.get(key) {
                            node.label = renamed.clone();
                            node.renamed_from = Some(key.to_string());
                            node.status = DiffStatus::Different;
                        }
                        if was_equal && node.status != DiffStatus::Equal {
                            local.summary.files_equal = local.summary.files_equal.saturating_sub(1);
                            local.summary.files_changed += 1;
                        }
                        Ok(node)
                    }
                    (Some(left_path), None) => {
                        let kind = detect_file(left_path);
                        let size = fs::metadata(left_path).map(|m| m.len()).unwrap_or(0);
                        local.summary.files_removed += 1;
                        Ok(DiffNode::new(
                            key,
                            DiffStatus::Different,
                            DiffBody::OneSided(OneSidedInfo {
                                side: PresenceSide::LeftOnly,
                                kind,
                                size,
                            }),
                        ))
                    }
                    (None, Some(right_path)) => {
                        let kind = detect_file(right_path);
                        let size = fs::metadata(right_path).map(|m| m.len()).unwrap_or(0);
                        local.summary.files_added += 1;
                        Ok(DiffNode::new(
                            key,
                            DiffStatus::Different,
                            DiffBody::OneSided(OneSidedInfo {
                                side: PresenceSide::RightOnly,
                                kind,
                                size,
                            }),
                        ))
                    }
                    (None, None) => Ok(DiffNode::new(
                        key,
                        DiffStatus::Equal,
                        DiffBody::Equal(EqualInfo {
                            kind: FileKind::Unknown,
                            note: "missing on both sides".to_string(),
                        }),
                    )),
                }
            },
        )?;

        let truncated =
            comparison.truncated || left_walk.scan_truncated || right_walk.scan_truncated;
        let node = DiffNode::new(
            label,
            entries_status(&comparison.entries),
            DiffBody::Directory(DirectoryDiff {
                entries: comparison.entries,
                total_entries: comparison.total_entries,
                truncated,
            }),
        );
        Ok(complete_unless(node, truncated))
    }

    fn compare_zip_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let left_stream = self.open_zip_stream(left, label, ctx)?;
        let right_stream = self.open_zip_stream(right, label, ctx)?;
        self.compare_stream_entries(label, &left_stream, &right_stream, "zip", depth, ctx)
    }

    fn open_zip_stream<'a>(
        &self,
        bytes: &'a [u8],
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<ZipStream<'a>> {
        self.build_zip_stream(
            ZipReader::Memory(std::io::Cursor::new(bytes)),
            ZipRawSource::Memory(bytes),
            label,
            ctx,
        )
    }

    fn open_zip_file_stream(
        &self,
        file: fs::File,
        raw: fs::File,
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<ZipStream<'static>> {
        self.build_zip_stream(
            ZipReader::File(file),
            ZipRawSource::File(ZipFileSource { file: raw }),
            label,
            ctx,
        )
    }

    fn try_compare_zip_files(
        &self,
        left: &Path,
        right: &Path,
        label: &str,
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<Option<DiffNode>> {
        let left_file = fs::File::open(left)?;
        let right_file = fs::File::open(right)?;
        let left_raw = fs::File::open(left)?;
        let right_raw = fs::File::open(right)?;
        let mut local = Ctx::child(ctx.excludes.clone(), ctx.budget.clone());
        let (left_result, right_result) = if self.options.jobs > 1 {
            let mut left_local = Ctx::child(ctx.excludes.clone(), ctx.budget.clone());
            let mut right_local = Ctx::child(ctx.excludes.clone(), ctx.budget.clone());
            let results = crate::parallel::join(
                || self.open_zip_file_stream(left_file, left_raw, label, &mut left_local),
                || self.open_zip_file_stream(right_file, right_raw, label, &mut right_local),
            );
            local.merge(left_local);
            local.merge(right_local);
            results
        } else {
            let left = self.open_zip_file_stream(left_file, left_raw, label, &mut local);
            let right = self.open_zip_file_stream(right_file, right_raw, label, &mut local);
            (left, right)
        };
        let (Ok(left_stream), Ok(right_stream)) = (left_result, right_result) else {
            return Ok(None);
        };
        let Ok(node) = self.compare_stream_entries(
            label,
            &left_stream,
            &right_stream,
            "zip",
            depth,
            &mut local,
        ) else {
            return Ok(None);
        };
        let omitted = local.omitted > 0;
        ctx.merge(local);
        Ok(Some(complete_unless(node, omitted)))
    }

    fn build_zip_stream<'a>(
        &self,
        reader: ZipReader<'a>,
        source: ZipRawSource<'a>,
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<ZipStream<'a>> {
        let mut archive = ZipArchive::new(reader)?;
        let total = archive.len();
        let limit = self.options.max_zip_entries;
        let mut entries = BTreeMap::new();
        if total > limit {
            ctx.omit();
        }
        for index in 0..total.min(limit) {
            let (
                name,
                size,
                compressed_size,
                data_start,
                crc32,
                compression,
                encrypted,
                is_lzma,
                is_dir,
            ) = {
                let raw = archive
                    .by_index_raw(index)
                    .map_err(|error| DiffError::Invalid(format!("zip entry #{index}: {error}")))?;
                let compression = raw.compression();
                (
                    normalize_archive_path(raw.name()),
                    raw.size(),
                    raw.compressed_size(),
                    raw.data_start(),
                    raw.crc32(),
                    compression,
                    raw.encrypted(),
                    matches!(compression, zip::CompressionMethod::Lzma),
                    raw.is_dir(),
                )
            };
            if is_dir {
                continue;
            }
            if size > self.options.max_file_bytes {
                ctx.warn(format!(
                    "{}: archive entry {name} is larger than the detailed-diff limit",
                    display_label(label)
                ));
                ctx.omit();
                continue;
            }
            let meta = ZipEntryMeta {
                index,
                size,
                compressed_size,
                data_start,
                crc32,
                compression,
                encrypted,
                is_lzma,
                is_comment: false,
            };
            insert_archive_entry(&mut entries, name, meta, label, ctx);
        }
        if total > limit {
            ctx.warn(format!(
                "{}: archive has {total} entries; only the first {limit} were read",
                display_label(label)
            ));
        }
        // ZIP comments are metadata too: two archives whose entries match but
        // whose comments differ are not identical.
        let comment = archive.comment().to_vec();
        if !comment.is_empty() {
            // Reserve a deterministic synthetic name that cannot collide with
            // a real entry, otherwise that entry's payload would be replaced
            // by the archive comment.
            let mut comment_name = ZIP_COMMENT_ENTRY.to_string();
            while entries.contains_key(&comment_name) {
                comment_name.push('_');
            }
            entries.insert(
                comment_name,
                ZipEntryMeta {
                    index: 0,
                    size: comment.len() as u64,
                    compressed_size: comment.len() as u64,
                    data_start: 0,
                    crc32: 0,
                    compression: zip::CompressionMethod::Stored,
                    encrypted: false,
                    is_lzma: false,
                    is_comment: true,
                },
            );
        }
        Ok(ZipStream {
            source,
            archive: Mutex::new(archive),
            entries,
            comment,
            charged: Mutex::new(BTreeSet::new()),
            stamps: Mutex::new(BTreeMap::new()),
            stopped: AtomicBool::new(false),
            max_file_bytes: self.options.max_file_bytes,
            label: label.to_string(),
        })
    }

    fn detect_stream_renames<S: StreamEntries>(
        &self,
        left: &S,
        right: &S,
        left_only: &[String],
        right_only: &[String],
        ctx: &mut Ctx,
    ) -> Result<BTreeMap<String, String>> {
        if left_only.is_empty() || right_only.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut right_by_size: BTreeMap<u64, Vec<&String>> = BTreeMap::new();
        for key in right_only {
            if let Some(size) = right.size(key) {
                right_by_size.entry(size).or_default().push(key);
            }
        }
        let mut buckets: BTreeMap<u64, BTreeMap<String, VecDeque<String>>> = BTreeMap::new();
        let mut loaded = BTreeSet::new();
        let mut pairs = BTreeMap::new();
        for left_key in left_only {
            let Some(left_size) = left.size(left_key) else {
                continue;
            };
            let Some(_) = right_by_size.get(&left_size) else {
                continue;
            };
            let Some(left_stamp) = left.stamp(left_key, ctx)? else {
                continue;
            };
            if !loaded.contains(&left_stamp.size) {
                let mut by_hash: BTreeMap<String, VecDeque<String>> = BTreeMap::new();
                if let Some(candidates) = right_by_size.get(&left_stamp.size) {
                    for candidate in candidates {
                        let Some(stamp) = right.stamp(candidate, ctx)? else {
                            continue;
                        };
                        if stamp.size == left_stamp.size {
                            by_hash
                                .entry(stamp.hash)
                                .or_default()
                                .push_back((*candidate).clone());
                        }
                    }
                }
                buckets.insert(left_stamp.size, by_hash);
                loaded.insert(left_stamp.size);
            }
            if let Some(queue) = buckets
                .get_mut(&left_stamp.size)
                .and_then(|by_hash| by_hash.get_mut(&left_stamp.hash))
                && let Some(candidate) = queue.pop_front()
            {
                pairs.insert(left_key.clone(), candidate);
            }
        }
        Ok(pairs)
    }

    fn compare_stream_entries<S: StreamEntries + Sync>(
        &self,
        label: &str,
        left: &S,
        right: &S,
        format: &str,
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let left_names = left.names();
        let right_names = right.names();
        let left_only: Vec<String> = left_names
            .iter()
            .filter(|key| !right.contains(key))
            .map(|key| (*key).to_string())
            .collect();
        let right_only: Vec<String> = right_names
            .iter()
            .filter(|key| !left.contains(key))
            .map(|key| (*key).to_string())
            .collect();
        let renames = self.detect_stream_renames(left, right, &left_only, &right_only, ctx)?;
        let renamed_right: BTreeSet<&str> = renames.values().map(String::as_str).collect();
        let mut keys: Vec<&str> = left_names
            .iter()
            .copied()
            .chain(right_names.iter().copied())
            .filter(|key| !renamed_right.contains(*key))
            .collect();
        keys.sort_unstable();
        keys.dedup();
        let total_entries = keys.len();
        let limit = self.options.max_zip_entries;
        let count_truncated = total_entries > limit;
        if count_truncated {
            ctx.warn(format!(
                "{}: archive entry limit ({limit}) reached; some entries were skipped",
                display_label(label)
            ));
            keys.truncate(limit);
        }
        let truncated = count_truncated;
        if let Some(progress) = &self.progress
            && progress.enabled()
        {
            progress.add_total(keys.len());
            progress.set_message(&format!("Comparing {}", display_label(label)));
        }
        let display = display_label(label).to_string();

        let mut nodes: Vec<Option<DiffNode>> = Vec::with_capacity(keys.len());
        nodes.resize_with(keys.len(), || None);
        let mut pending: Vec<usize> = Vec::new();
        for (key_index, &key) in keys.iter().enumerate() {
            let right_key = renames.get(key).map(String::as_str).unwrap_or(key);
            let left_size = left.size(key);
            let right_size = right.size(right_key);
            match (left_size, right_size) {
                (Some(left_size), Some(right_size)) => {
                    // The central directory already tells us the unpacked
                    // sizes. Different sizes cannot be equal, so skip the
                    // first read and materialise them only for the detailed
                    // comparison below.
                    if left_size != right_size {
                        pending.push(key_index);
                        continue;
                    }
                    let total_size = left_size.saturating_add(right_size);
                    let entry_progress = self.entry_progress(key, total_size);
                    let kind_hint = extension_kind(key);
                    let fast_equal = !renames.contains_key(key)
                        && !is_arsc_name(key)
                        && kind_hint.is_some_and(|kind| {
                            !(kind == FileKind::Executable
                                && self
                                    .options
                                    .decompile
                                    .as_ref()
                                    .is_some_and(|options| options.allow_native))
                        });
                    let representation = if fast_equal {
                        left.equal_without_materializing(key, right, right_key)
                    } else {
                        None
                    };
                    match representation {
                        Some(equal) if equal => {
                            if let Some(progress) = &entry_progress {
                                progress.handle().add_entry_bytes(total_size);
                            }
                            if let Some(kind) = kind_hint {
                                let node = self.equal_archive_pair(key, kind, ctx);
                                nodes[key_index] = Some(node);
                            }
                        }
                        Some(_) => pending.push(key_index),
                        None => {
                            let left_data = left.read_with_progress(
                                key,
                                ctx,
                                entry_progress.as_ref().map(EntryProgress::handle),
                            )?;
                            let right_data = right.read_with_progress(
                                right_key,
                                ctx,
                                entry_progress.as_ref().map(EntryProgress::handle),
                            )?;
                            match (left_data, right_data) {
                                (Some(left_data), Some(right_data)) => {
                                    if left_data == right_data {
                                        let node = self.compare_archive_pair(
                                            key,
                                            &left_data,
                                            &right_data,
                                            renames.get(key).map(String::as_str),
                                            depth,
                                            ctx,
                                        )?;
                                        nodes[key_index] = Some(node);
                                    } else {
                                        pending.push(key_index);
                                    }
                                }
                                (Some(left_data), None) => {
                                    let node = self.one_sided_archive_node(
                                        key,
                                        PresenceSide::LeftOnly,
                                        &left_data,
                                        ctx,
                                    );
                                    nodes[key_index] = Some(node);
                                }
                                (None, Some(right_data)) => {
                                    let node = self.one_sided_archive_node(
                                        key,
                                        PresenceSide::RightOnly,
                                        &right_data,
                                        ctx,
                                    );
                                    nodes[key_index] = Some(node);
                                }
                                (None, None) => {}
                            }
                        }
                    }
                }
                (Some(_), None) => {
                    if let Some(stamp) = left.stamp(key, ctx)? {
                        nodes[key_index] = Some(self.one_sided_archive_stamp(
                            key,
                            PresenceSide::LeftOnly,
                            stamp.kind,
                            stamp.size,
                            ctx,
                        ));
                    }
                }
                (None, Some(_)) => {
                    if let Some(stamp) = right.stamp(right_key, ctx)? {
                        nodes[key_index] = Some(self.one_sided_archive_stamp(
                            key,
                            PresenceSide::RightOnly,
                            stamp.kind,
                            stamp.size,
                            ctx,
                        ));
                    }
                }
                (None, None) => {}
            }
            if let Some(progress) = &self.progress
                && progress.enabled()
                && nodes[key_index].is_some()
            {
                progress.inc(&format!("{display}: {key}"));
            }
        }

        // Re-read changed pairs in bounded batches, then run the detailed
        // comparison in parallel. Payloads leave memory as soon as the batch
        // finishes, so peak usage follows the batch budget instead of the
        // archive size. Entries that can be decoded independently (ZIP
        // Stored/Deflate) are also loaded in parallel; the shared budget is
        // pre-checked so this preserves deterministic budget behavior.
        const BATCH_BYTES: u64 = 32 * 1024 * 1024;
        let batch_limit = self.options.jobs.max(1).saturating_mul(2).max(2);
        let mut index = 0usize;
        while index < pending.len() {
            let mut specs: Vec<(usize, String, String, u64)> = Vec::new();
            let mut estimated_bytes = 0u64;
            while index < pending.len()
                && specs.len() < batch_limit
                && estimated_bytes < BATCH_BYTES
            {
                let pending_index = pending[index];
                index += 1;
                let key_str = keys[pending_index];
                let key = key_str.to_string();
                let right_key = renames.get(key_str).cloned().unwrap_or_else(|| key.clone());
                let total_bytes = left
                    .size(key_str)
                    .unwrap_or(0)
                    .saturating_add(right.size(&right_key).unwrap_or(0));
                estimated_bytes = estimated_bytes.saturating_add(total_bytes);
                specs.push((pending_index, key, right_key, total_bytes));
            }
            if specs.is_empty() {
                continue;
            }
            // Reserve the entire batch atomically before parallel decoding.
            // Workers charge a private budget capped at the reserved amount,
            // and the parent settles the actual usage once, so thread
            // scheduling cannot change which entries fit the shared budget.
            let load_budget = ctx.budget.clone();
            let batch_reservation = if self.options.jobs > 1
                && specs.iter().all(|(_, key, right_key, _)| {
                    left.supports_parallel_read(key) && right.supports_parallel_read(right_key)
                }) {
                load_budget.reserve(estimated_bytes)
            } else {
                None
            };
            let mut loaded: Vec<LoadedStreamEntry> = Vec::with_capacity(specs.len());
            if let Some(mut batch_reservation) = batch_reservation {
                let excludes = ctx.excludes.clone();
                let batch_budget = Arc::new(ResourceBudget::new(estimated_bytes));
                let results: Vec<Result<LoadedStreamEntryWithCtx>> = crate::parallel::run(|| {
                    specs
                        .par_iter()
                        .map(|(pending_index, key, right_key, total_bytes)| {
                            let mut local = Ctx::child(excludes.clone(), batch_budget.clone());
                            let entry_progress = self.entry_progress(key, *total_bytes);
                            let left_data = left.read_with_progress(
                                key,
                                &mut local,
                                entry_progress.as_ref().map(EntryProgress::handle),
                            )?;
                            let right_data = right.read_with_progress(
                                right_key,
                                &mut local,
                                entry_progress.as_ref().map(EntryProgress::handle),
                            )?;
                            Ok((
                                *pending_index,
                                key.clone(),
                                right_key.clone(),
                                left_data,
                                right_data,
                                local,
                            ))
                        })
                        .collect()
                });
                let actual = batch_budget.expanded_bytes();
                let settled = batch_reservation.record(actual);
                for result in results {
                    let (pending_index, key, right_key, left_data, right_data, local) = result?;
                    ctx.merge(local);
                    loaded.push((pending_index, key, right_key, left_data, right_data));
                }
                if !settled {
                    ctx.budget_exhausted(&display);
                    ctx.omit();
                    loaded.clear();
                }
            } else {
                for (pending_index, key, right_key, total_bytes) in specs {
                    let entry_progress = self.entry_progress(&key, total_bytes);
                    let left_data = left.read_with_progress(
                        &key,
                        ctx,
                        entry_progress.as_ref().map(EntryProgress::handle),
                    )?;
                    let right_data = right.read_with_progress(
                        &right_key,
                        ctx,
                        entry_progress.as_ref().map(EntryProgress::handle),
                    )?;
                    loaded.push((pending_index, key, right_key, left_data, right_data));
                }
            }
            let mut batch: Vec<LoadedStreamBatch> = Vec::new();
            for (pending_index, key, right_key, left_data, right_data) in loaded {
                match (left_data, right_data) {
                    (Some(left_data), Some(right_data)) => {
                        batch.push((pending_index, key, right_key, left_data, right_data));
                    }
                    (Some(left_data), None) => {
                        let node = self.one_sided_archive_node(
                            &key,
                            PresenceSide::LeftOnly,
                            &left_data,
                            ctx,
                        );
                        nodes[pending_index] = Some(node);
                    }
                    (None, Some(right_data)) => {
                        let node = self.one_sided_archive_node(
                            &key,
                            PresenceSide::RightOnly,
                            &right_data,
                            ctx,
                        );
                        nodes[pending_index] = Some(node);
                    }
                    (None, None) => {}
                }
            }
            if batch.is_empty() {
                continue;
            }
            let process =
                |(pending_index, _key, _right_key, left_data, right_data): &LoadedStreamBatch| {
                    let key = keys[*pending_index];
                    let total = (left_data.len() + right_data.len()) as u64;
                    let entry_progress = self.entry_progress(key, total);
                    if let Some(progress) = &entry_progress {
                        progress.handle().add_entry_bytes(total);
                    }
                    let mut local = Ctx::child(ctx.excludes.clone(), ctx.budget.clone());
                    let node = match crate::panic_guard::catch_silent(|| {
                        self.compare_archive_pair(
                            key,
                            left_data,
                            right_data,
                            renames.get(key).map(String::as_str),
                            depth,
                            &mut local,
                        )
                    }) {
                        Ok(result) => result,
                        Err(()) => {
                            local = Ctx::child(ctx.excludes.clone(), ctx.budget.clone());
                            local.warn(format!(
                                "{display}: {key}: comparison panicked; falling back to binary"
                            ));
                            let node =
                                self.compare_binary_bytes(key, left_data, right_data, &mut local);
                            local.summary.files_compared += 1;
                            if node.status == DiffStatus::Equal {
                                local.summary.files_equal += 1;
                            } else {
                                local.summary.files_changed += 1;
                            }
                            Ok(node)
                        }
                    };
                    (*pending_index, key.to_string(), node, local)
                };
            let results: Vec<(usize, String, Result<DiffNode>, Ctx)> = if self.options.jobs == 1 {
                batch.iter().map(process).collect()
            } else {
                crate::parallel::run(|| batch.par_iter().map(process).collect())
            };
            for (pending_index, key, result, local) in results {
                ctx.merge(local);
                let node = result?;
                if let Some(progress) = &self.progress
                    && progress.enabled()
                {
                    progress.inc(&format!("{display}: {key}"));
                }
                nodes[pending_index] = Some(node);
            }
        }

        let mut entries: Vec<DiffNode> = Vec::with_capacity(nodes.len());
        entries.extend(nodes.into_iter().flatten());
        let node = DiffNode::new(
            label,
            entries_status(&entries),
            DiffBody::Archive(ArchiveDiff {
                format: format.to_string(),
                entries,
                total_entries,
                truncated,
            }),
        );
        Ok(complete_unless(node, truncated))
    }

    fn compare_7z_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let (left_entries, right_entries) = if self.options.jobs > 1 {
            // Reserve both sides' declared sizes atomically before decoding in
            // parallel. Workers then share a private budget capped at the
            // reservation (settled to actual bytes afterwards), so thread
            // scheduling cannot change which side consumes the shared budget.
            // If the reservation does not fit, fall back to sequential reads
            // so tight-budget results stay identical to `jobs == 1`.
            let estimates = match (
                seven_zip_declared_total(left, self.options.max_file_bytes),
                seven_zip_declared_total(right, self.options.max_file_bytes),
            ) {
                (Ok(left_total), Ok(right_total)) => Some((left_total, right_total)),
                _ => None,
            };
            let shared_budget = ctx.budget.clone();
            if let Some((left_estimate, right_estimate)) = estimates
                && let Some(mut reservation) =
                    shared_budget.reserve(left_estimate.saturating_add(right_estimate))
            {
                let left_budget = Arc::new(ResourceBudget::new(left_estimate));
                let right_budget = Arc::new(ResourceBudget::new(right_estimate));
                let mut left_local = Ctx::child(ctx.excludes.clone(), left_budget.clone());
                let mut right_local = Ctx::child(ctx.excludes.clone(), right_budget.clone());
                let (left_result, right_result) = crate::parallel::join(
                    || self.read_7z_entries(left, label, &mut left_local),
                    || self.read_7z_entries(right, label, &mut right_local),
                );
                let left_actual = left_budget.expanded_bytes();
                let right_actual = right_budget.expanded_bytes();
                let actual = if left_result.is_err() {
                    left_actual
                } else {
                    left_actual.saturating_add(right_actual)
                };
                if !reservation.record(actual) {
                    // Unreachable while the private budget caps match the
                    // reservation, but charge the actual bytes defensively.
                    drop(reservation);
                    if !ctx.budget.charge(actual) {
                        ctx.budget_exhausted(label);
                    }
                }
                ctx.merge(left_local);
                let left_entries = left_result?;
                ctx.merge(right_local);
                (left_entries, right_result?)
            } else {
                (
                    self.read_7z_entries(left, label, ctx)?,
                    self.read_7z_entries(right, label, ctx)?,
                )
            }
        } else {
            (
                self.read_7z_entries(left, label, ctx)?,
                self.read_7z_entries(right, label, ctx)?,
            )
        };
        self.compare_archive_entries(label, &left_entries, &right_entries, "7z", depth, ctx)
    }

    fn read_7z_entries(
        &self,
        bytes: &[u8],
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let cursor = std::io::Cursor::new(bytes);
        let mut reader = sevenz_rust::SevenZReader::new(
            cursor,
            bytes.len() as u64,
            sevenz_rust::Password::empty(),
        )
        .map_err(|error| DiffError::Invalid(format!("7z: {error}")))?;
        let mut entries = BTreeMap::new();
        let mut seen_entries = 0usize;
        reader
            .for_each_entries(|entry, reader| {
                if entry.is_directory() {
                    return Ok(true);
                }
                if seen_entries >= self.options.max_zip_entries {
                    ctx.warn(format!(
                        "{}: archive entry limit ({}) reached; some entries were skipped",
                        display_label(label),
                        self.options.max_zip_entries
                    ));
                    ctx.omit();
                    return Ok(false);
                }
                seen_entries += 1;
                let name = normalize_archive_path(entry.name());
                let declared = entry.size();
                if declared > self.options.max_file_bytes {
                    ctx.warn(format!(
                        "{}: archive entry {name} is larger than the detailed-diff limit",
                        display_label(label)
                    ));
                    ctx.omit();
                    return Ok(true);
                }
                let budget = ctx.budget.clone();
                let Some(mut reservation) = budget.reserve(declared) else {
                    ctx.budget_exhausted(label);
                    return Ok(false);
                };
                let mut data = Vec::with_capacity(reserve_for_declared(declared));
                reader
                    .take(declared.saturating_add(1))
                    .read_to_end(&mut data)?;
                if data.len() as u64 > declared {
                    ctx.warn(format!(
                        "{}: 7z entry {name} exceeds its declared size",
                        display_label(label)
                    ));
                    ctx.omit();
                    return Ok(true);
                }
                if !reservation.record(data.len() as u64) {
                    ctx.budget_exhausted(label);
                    return Ok(false);
                }
                insert_archive_entry(&mut entries, name, data, label, ctx);
                Ok(true)
            })
            .map_err(|error| DiffError::Invalid(format!("7z: {error}")))?;
        Ok(entries)
    }

    fn compare_rpm_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let left_entries = self.read_rpm_entries(left, label, ctx)?;
        let right_entries = self.read_rpm_entries(right, label, ctx)?;
        self.compare_archive_entries(label, &left_entries, &right_entries, "rpm", depth, ctx)
    }

    fn read_rpm_entries(
        &self,
        bytes: &[u8],
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let input = std::io::Cursor::new(bytes.to_vec());
        let mut reader = rpm::PackageReader::parse(input)
            .map_err(|error| DiffError::Invalid(format!("rpm: {error}")))?;
        let mut entries = BTreeMap::new();
        let mut metadata = serde_json::Map::new();
        for (key, value) in [
            ("name", reader.metadata.get_name()),
            ("version", reader.metadata.get_version()),
            ("release", reader.metadata.get_release()),
            ("arch", reader.metadata.get_arch()),
        ] {
            if let Ok(value) = value {
                metadata.insert(
                    key.to_string(),
                    serde_json::Value::String(value.to_string()),
                );
            }
        }
        if !metadata.is_empty() {
            insert_archive_entry(
                &mut entries,
                ".rpm-metadata.json".to_string(),
                serde_json::to_vec_pretty(&serde_json::Value::Object(metadata))
                    .map_err(|error| DiffError::Invalid(format!("rpm metadata: {error}")))?,
                label,
                ctx,
            );
        }
        while let Some(file) = reader
            .next_file()
            .map_err(|error| DiffError::Invalid(format!("rpm: {error}")))?
        {
            if !file.has_payload() {
                continue;
            }
            let name = normalize_archive_path(&file.metadata.path().to_string_lossy());
            if name.is_empty() {
                continue;
            }
            if entries.len() >= self.options.max_zip_entries {
                ctx.warn(format!(
                    "{}: archive entry limit ({}) reached; some entries were skipped",
                    display_label(label),
                    self.options.max_zip_entries
                ));
                ctx.omit();
                break;
            }
            let declared = file.metadata.size() as u64;
            if declared > self.options.max_file_bytes {
                ctx.warn(format!(
                    "{}: archive entry {name} is larger than the detailed-diff limit",
                    display_label(label)
                ));
                ctx.omit();
                continue;
            }
            let budget = ctx.budget.clone();
            let Some(mut reservation) = budget.reserve(declared) else {
                ctx.budget_exhausted(label);
                break;
            };
            let mut data = Vec::with_capacity(reserve_for_declared(declared));
            file.take(declared.saturating_add(1))
                .read_to_end(&mut data)?;
            if data.len() as u64 > declared {
                ctx.warn(format!(
                    "{}: rpm entry {name} exceeds its declared size",
                    display_label(label)
                ));
                ctx.omit();
                continue;
            }
            if !reservation.record(data.len() as u64) {
                ctx.budget_exhausted(label);
                break;
            }
            insert_archive_entry(&mut entries, name, data, label, ctx);
        }
        Ok(entries)
    }

    fn compare_cab_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let left_entries = self.read_cab_entries(left, label, ctx)?;
        let right_entries = self.read_cab_entries(right, label, ctx)?;
        self.compare_archive_entries(label, &left_entries, &right_entries, "cab", depth, ctx)
    }

    fn read_cab_entries(
        &self,
        bytes: &[u8],
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut cabinet = cab::Cabinet::new(std::io::Cursor::new(bytes))
            .map_err(|error| DiffError::Invalid(format!("cab: {error}")))?;
        let limit = self.options.max_zip_entries;
        let mut names = Vec::new();
        let mut truncated = false;
        'folders: for folder in cabinet.folder_entries() {
            for file in folder.file_entries() {
                if names.len() >= limit {
                    truncated = true;
                    break 'folders;
                }
                names.push((file.name().to_string(), file.uncompressed_size()));
            }
        }
        if truncated {
            ctx.warn(format!(
                "{}: cab entry limit ({limit}) reached; some entries were skipped",
                display_label(label)
            ));
            ctx.omit();
        }
        let mut entries = BTreeMap::new();
        for (raw_name, declared) in names {
            let name = normalize_archive_path(&raw_name);
            let declared = u64::from(declared);
            if declared > self.options.max_file_bytes {
                ctx.warn(format!(
                    "{}: archive entry {name} exceeds the detailed-diff limit",
                    display_label(label)
                ));
                ctx.omit();
                continue;
            }
            let budget = ctx.budget.clone();
            let Some(mut reservation) = budget.reserve(declared) else {
                ctx.budget_exhausted(label);
                break;
            };
            let mut reader = cabinet
                .read_file(&raw_name)
                .map_err(|error| DiffError::Invalid(format!("cab {name}: {error}")))?;
            let mut data = Vec::with_capacity(reserve_for_declared(declared));
            read_bounded(&mut reader, declared, &mut data)
                .map_err(|error| DiffError::Invalid(format!("cab {name}: {error}")))?;
            if data.len() as u64 > declared {
                ctx.warn(format!(
                    "{}: cab entry {name} exceeds its declared size",
                    display_label(label)
                ));
                ctx.omit();
                continue;
            }
            if !reservation.record(data.len() as u64) {
                ctx.budget_exhausted(label);
                break;
            }
            insert_archive_entry(&mut entries, name, data, label, ctx);
        }
        Ok(entries)
    }

    fn compare_xar_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let left_entries = self.read_xar_entries(left, label, ctx)?;
        let right_entries = self.read_xar_entries(right, label, ctx)?;
        self.compare_archive_entries(label, &left_entries, &right_entries, "xar", depth, ctx)
    }

    fn read_xar_entries(
        &self,
        bytes: &[u8],
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        if bytes.len() < 28 || !bytes.starts_with(b"xar!") {
            return Err(DiffError::Invalid("xar: truncated header".to_string()));
        }
        let header_size = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
        if !(28..=bytes.len()).contains(&header_size) {
            return Err(DiffError::Invalid("xar: invalid header size".to_string()));
        }
        let version = u16::from_be_bytes([bytes[6], bytes[7]]);
        if version != 1 {
            return Err(DiffError::Invalid(format!(
                "xar: unsupported header version {version}"
            )));
        }
        let toc_compressed = usize::try_from(u64::from_be_bytes(
            bytes[8..16]
                .try_into()
                .map_err(|_| DiffError::Invalid("xar: truncated header".to_string()))?,
        ))
        .map_err(|_| DiffError::Invalid("xar: table of contents size overflow".to_string()))?;
        let toc_uncompressed_u64 = u64::from_be_bytes(
            bytes[16..24]
                .try_into()
                .map_err(|_| DiffError::Invalid("xar: truncated header".to_string()))?,
        );
        let toc_uncompressed = usize::try_from(toc_uncompressed_u64).map_err(|_| {
            DiffError::Invalid("xar: table of contents size exceeds address space".to_string())
        })?;
        let checksum_alg = u32::from_be_bytes(
            bytes[24..28]
                .try_into()
                .map_err(|_| DiffError::Invalid("xar: truncated header".to_string()))?,
        );
        let toc_end = header_size
            .checked_add(toc_compressed)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| DiffError::Invalid("xar: truncated table of contents".to_string()))?;
        // The header's declared TOC size is untrusted: it bounds only the
        // pre-allocation (capped), while the actual decompressed bytes are
        // read through the per-file limit before the size is compared.
        if toc_uncompressed_u64 > self.options.max_file_bytes {
            return Err(DiffError::Invalid(format!(
                "xar: table of contents declares {toc_uncompressed} bytes, above the detailed-diff limit"
            )));
        }
        let toc_compressed_slice = bytes
            .get(header_size..toc_end)
            .ok_or_else(|| DiffError::Invalid("xar: truncated table of contents".to_string()))?;
        let budget = ctx.budget.clone();
        let Some(mut toc_reservation) = budget.reserve(toc_uncompressed_u64) else {
            ctx.budget_exhausted(label);
            return Err(DiffError::Invalid(
                "xar: table of contents exceeds the expanded-bytes budget".to_string(),
            ));
        };
        let mut toc = Vec::with_capacity(reserve_for_declared(toc_uncompressed as u64));
        let mut toc_decoder = flate2::read::ZlibDecoder::new(toc_compressed_slice);
        read_bounded(&mut toc_decoder, toc_uncompressed_u64, &mut toc)
            .map_err(|error| DiffError::Invalid(format!("xar toc: {error}")))?;
        if toc.len() != toc_uncompressed {
            return Err(DiffError::Invalid(format!(
                "xar: table of contents size mismatch ({} != {toc_uncompressed})",
                toc.len()
            )));
        }
        if toc_decoder.total_in() != toc_compressed_slice.len() as u64 {
            return Err(DiffError::Invalid(
                "xar: trailing data after compressed table of contents".to_string(),
            ));
        }
        if !toc_reservation.record(toc.len() as u64) {
            ctx.budget_exhausted(label);
            return Err(DiffError::Invalid(
                "xar: table of contents exceeds the expanded-bytes budget".to_string(),
            ));
        }
        drop(toc_reservation);
        let xml = String::from_utf8(toc)
            .map_err(|_| DiffError::Invalid("xar: table of contents is not UTF-8".to_string()))?;
        let heap = bytes
            .get(toc_end..)
            .ok_or_else(|| DiffError::Invalid("xar: truncated table of contents".to_string()))?;

        #[derive(Default)]
        struct DataSpec {
            length: u64,
            offset: u64,
            size: u64,
            encoding: String,
            archived_checksum: Option<(String, String)>,
            extracted_checksum: Option<(String, String)>,
        }

        #[derive(Default)]
        struct Frame {
            name: String,
            kind: String,
            link: String,
            data: Option<DataSpec>,
            directory_pushed: bool,
        }

        struct EntrySpec {
            path: String,
            kind: String,
            link: String,
            data: Option<DataSpec>,
        }

        struct TocChecksum {
            style: String,
            offset: u64,
            size: u64,
        }

        #[derive(Clone, Copy)]
        enum FieldTarget {
            Frame,
            TocChecksum,
        }

        let validate_attributes = |event: &quick_xml::events::BytesStart<'_>| -> Result<()> {
            let mut seen = BTreeSet::new();
            for attribute in event.attributes().with_checks(false) {
                let attribute =
                    attribute.map_err(|error| DiffError::Invalid(format!("xar toc: {error}")))?;
                let key = attribute.key.as_ref().to_string();
                if !seen.insert(key.clone()) {
                    return Err(DiffError::Invalid(format!(
                        "xar toc: duplicate attribute '{key}'"
                    )));
                }
            }
            Ok(())
        };
        let attribute =
            |event: &quick_xml::events::BytesStart<'_>, wanted: &str| -> Result<Option<String>> {
                let mut found = None;
                for attribute in event.attributes().with_checks(false) {
                    let attribute = attribute
                        .map_err(|error| DiffError::Invalid(format!("xar toc: {error}")))?;
                    if attribute.key.local_name().as_ref() == wanted {
                        if found.is_some() {
                            return Err(DiffError::Invalid(format!(
                                "xar toc: duplicate attribute '{wanted}'"
                            )));
                        }
                        found = Some(
                            attribute
                                .normalized_value(XmlVersion::Implicit1_0)
                                .map_err(|error| DiffError::Invalid(format!("xar toc: {error}")))?
                                .into_owned(),
                        );
                    }
                }
                Ok(found)
            };

        let mut frames: Vec<Frame> = Vec::new();
        let mut directories: Vec<String> = Vec::new();
        let mut specs: Vec<EntrySpec> = Vec::new();
        let mut stack: Vec<String> = Vec::new();
        let mut field: Option<(String, FieldTarget)> = None;
        let mut text = String::new();
        let mut toc_checksum: Option<TocChecksum> = None;
        let mut toc_count = 0usize;
        let mut root_seen = false;
        let mut root_closed = false;
        let mut reader = quick_xml::Reader::from_str(&xml);
        reader.config_mut().trim_text(true);

        loop {
            match reader.read_event() {
                Ok(Event::Start(start)) => {
                    validate_attributes(&start)?;
                    let name = start.local_name().as_ref().to_string();
                    let parent = stack.last().cloned();
                    let grandparent = if stack.len() >= 2 {
                        stack.get(stack.len() - 2).cloned()
                    } else {
                        None
                    };
                    let in_main_data =
                        parent.as_deref() == Some("data") && grandparent.as_deref() == Some("file");
                    if stack.is_empty() {
                        if root_closed {
                            return Err(DiffError::Invalid(
                                "xar toc: trailing XML element after root".to_string(),
                            ));
                        }
                        if root_seen {
                            return Err(DiffError::Invalid(
                                "xar toc: multiple root elements".to_string(),
                            ));
                        }
                        root_seen = true;
                        if name != "xar" {
                            return Err(DiffError::Invalid(format!(
                                "xar toc: root element is not xar: {name}"
                            )));
                        }
                    }
                    if name == "toc" && parent.as_deref() == Some("xar") {
                        toc_count += 1;
                        if toc_count > 1 {
                            return Err(DiffError::Invalid(
                                "xar toc: multiple toc elements".to_string(),
                            ));
                        }
                    }
                    match name.as_str() {
                        "file" => {
                            if !stack.iter().any(|element| element == "toc") {
                                return Err(DiffError::Invalid(
                                    "xar toc: file element outside toc".to_string(),
                                ));
                            }
                            frames.push(Frame::default());
                        }
                        "data" if parent.as_deref() == Some("file") => {
                            if let Some(frame) = frames.last_mut() {
                                let data = frame.data.get_or_insert_with(DataSpec::default);
                                if let Some(style) = attribute(&start, "style")? {
                                    data.encoding = style;
                                }
                            }
                        }
                        "encoding" if in_main_data => {
                            if let Some(frame) = frames.last_mut()
                                && let Some(style) = attribute(&start, "style")?
                            {
                                frame.data.get_or_insert_with(DataSpec::default).encoding = style;
                            }
                        }
                        "name" | "type" | "link" if parent.as_deref() == Some("file") => {
                            field = Some((name.clone(), FieldTarget::Frame));
                            text.clear();
                        }
                        "length" | "offset" | "size" if in_main_data => {
                            field = Some((name.clone(), FieldTarget::Frame));
                            text.clear();
                        }
                        "archived-checksum" | "extracted-checksum" if in_main_data => {
                            let style = attribute(&start, "style")?.unwrap_or_default();
                            if let Some(frame) = frames.last_mut() {
                                let data = frame.data.get_or_insert_with(DataSpec::default);
                                if name == "archived-checksum" {
                                    data.archived_checksum = Some((style, String::new()));
                                } else {
                                    data.extracted_checksum = Some((style, String::new()));
                                }
                            }
                            field = Some((name.clone(), FieldTarget::Frame));
                            text.clear();
                        }
                        "checksum" if parent.as_deref() == Some("toc") => {
                            let style = attribute(&start, "style")?.unwrap_or_default();
                            toc_checksum = Some(TocChecksum {
                                style,
                                offset: 0,
                                size: 0,
                            });
                        }
                        "offset" | "size"
                            if parent.as_deref() == Some("checksum")
                                && grandparent.as_deref() == Some("toc") =>
                        {
                            field = Some((name.clone(), FieldTarget::TocChecksum));
                            text.clear();
                        }
                        _ => {}
                    }
                    stack.push(name);
                }
                Ok(Event::Empty(empty)) => {
                    validate_attributes(&empty)?;
                    let name = empty.local_name().as_ref().to_string();
                    let parent = stack.last().cloned();
                    let grandparent = if stack.len() >= 2 {
                        stack.get(stack.len() - 2).cloned()
                    } else {
                        None
                    };
                    let in_main_data =
                        parent.as_deref() == Some("data") && grandparent.as_deref() == Some("file");
                    if stack.is_empty() {
                        if root_closed {
                            return Err(DiffError::Invalid(
                                "xar toc: trailing XML element after root".to_string(),
                            ));
                        }
                        if root_seen {
                            return Err(DiffError::Invalid(
                                "xar toc: multiple root elements".to_string(),
                            ));
                        }
                        root_seen = true;
                        if name != "xar" {
                            return Err(DiffError::Invalid(format!(
                                "xar toc: root element is not xar: {name}"
                            )));
                        }
                        root_closed = true;
                        continue;
                    }
                    match name.as_str() {
                        "data" if parent.as_deref() == Some("file") => {
                            if let Some(frame) = frames.last_mut() {
                                let data = frame.data.get_or_insert_with(DataSpec::default);
                                if let Some(style) = attribute(&empty, "style")? {
                                    data.encoding = style;
                                }
                            }
                        }
                        "encoding" if in_main_data => {
                            if let Some(frame) = frames.last_mut()
                                && let Some(style) = attribute(&empty, "style")?
                            {
                                frame.data.get_or_insert_with(DataSpec::default).encoding = style;
                            }
                        }
                        "archived-checksum" | "extracted-checksum" if in_main_data => {
                            let style = attribute(&empty, "style")?.unwrap_or_default();
                            if let Some(frame) = frames.last_mut() {
                                let data = frame.data.get_or_insert_with(DataSpec::default);
                                if name == "archived-checksum" {
                                    data.archived_checksum = Some((style, String::new()));
                                } else {
                                    data.extracted_checksum = Some((style, String::new()));
                                }
                            }
                        }
                        "checksum" if parent.as_deref() == Some("toc") => {
                            let style = attribute(&empty, "style")?.unwrap_or_default();
                            toc_checksum = Some(TocChecksum {
                                style,
                                offset: 0,
                                size: 0,
                            });
                        }
                        _ => {}
                    }
                }
                Ok(Event::Text(event)) => {
                    if field.is_some() {
                        text.push_str(&event.xml_content(XmlVersion::Implicit1_0));
                    } else if stack.is_empty() {
                        let value = event.xml_content(XmlVersion::Implicit1_0);
                        if !value.trim().is_empty() {
                            return Err(DiffError::Invalid(
                                "xar toc: trailing text outside XML root".to_string(),
                            ));
                        }
                    }
                }
                Ok(Event::CData(event)) => {
                    if field.is_some() {
                        text.push_str(event.as_ref());
                    } else if stack.is_empty() && !event.as_ref().chars().all(char::is_whitespace) {
                        return Err(DiffError::Invalid(
                            "xar toc: trailing text outside XML root".to_string(),
                        ));
                    }
                }
                Ok(Event::End(end)) => {
                    let name = end.local_name().as_ref().to_string();
                    if let Some((field_name, target)) = field.clone()
                        && field_name == name
                    {
                        match field_name.as_str() {
                            "name" => {
                                if let Some(frame) = frames.last_mut() {
                                    frame.name = text.clone();
                                    if frame.kind == "directory"
                                        && !frame.name.is_empty()
                                        && !frame.directory_pushed
                                    {
                                        directories.push(frame.name.clone());
                                        frame.directory_pushed = true;
                                    }
                                }
                            }
                            "type" => {
                                if let Some(frame) = frames.last_mut() {
                                    frame.kind = text.clone();
                                    if frame.kind == "directory"
                                        && !frame.name.is_empty()
                                        && !frame.directory_pushed
                                    {
                                        directories.push(frame.name.clone());
                                        frame.directory_pushed = true;
                                    }
                                }
                            }
                            "link" => {
                                if let Some(frame) = frames.last_mut() {
                                    frame.link = text.clone();
                                }
                            }
                            "length" | "offset" | "size" => {
                                let value = xar_parse_u64_field(&text, &field_name)?;
                                match target {
                                    FieldTarget::Frame => {
                                        if let Some(frame) = frames.last_mut() {
                                            let data =
                                                frame.data.get_or_insert_with(DataSpec::default);
                                            match field_name.as_str() {
                                                "length" => data.length = value,
                                                "offset" => data.offset = value,
                                                _ => data.size = value,
                                            }
                                        }
                                    }
                                    FieldTarget::TocChecksum => {
                                        if let Some(checksum) = toc_checksum.as_mut() {
                                            if field_name == "offset" {
                                                checksum.offset = value;
                                            } else {
                                                checksum.size = value;
                                            }
                                        }
                                    }
                                }
                            }
                            "archived-checksum" | "extracted-checksum" => {
                                if let Some(frame) = frames.last_mut() {
                                    let data = frame.data.get_or_insert_with(DataSpec::default);
                                    let digest = text.trim().to_string();
                                    let slot = if field_name == "archived-checksum" {
                                        &mut data.archived_checksum
                                    } else {
                                        &mut data.extracted_checksum
                                    };
                                    if let Some(pair) = slot {
                                        pair.1 = digest;
                                    } else {
                                        *slot = Some((String::new(), digest));
                                    }
                                }
                            }
                            _ => {}
                        }
                        field = None;
                        text.clear();
                    }
                    if name == "file" {
                        let frame = frames.pop().ok_or_else(|| {
                            DiffError::Invalid("xar: unbalanced file".to_string())
                        })?;
                        if frame.directory_pushed {
                            directories.pop();
                        }
                        if matches!(frame.kind.as_str(), "" | "file" | "symlink")
                            && frame.name.is_empty()
                        {
                            return Err(DiffError::Invalid("xar: entry has no name".to_string()));
                        }
                        let mut path = directories.join("/");
                        if !path.is_empty() {
                            path.push('/');
                        }
                        path.push_str(&frame.name);
                        let path = normalize_archive_path(&path);
                        if frame.kind == "symlink" {
                            specs.push(EntrySpec {
                                path,
                                kind: "symlink".to_string(),
                                link: frame.link,
                                data: None,
                            });
                        } else if frame.kind.is_empty() || frame.kind == "file" {
                            specs.push(EntrySpec {
                                path,
                                kind: "file".to_string(),
                                link: String::new(),
                                data: frame.data,
                            });
                        } else if frame.data.is_some() {
                            // Keep unknown special-file payload ranges accounted
                            // for so valid archives with extra payloads are not
                            // rejected as trailing heap data.
                            specs.push(EntrySpec {
                                path,
                                kind: "ignored".to_string(),
                                link: String::new(),
                                data: frame.data,
                            });
                        }
                    }
                    if stack.last().map(String::as_str) != Some(name.as_str()) {
                        return Err(DiffError::Invalid(format!(
                            "xar toc: mismatched closing tag {name}"
                        )));
                    }
                    stack.pop();
                    if stack.is_empty() {
                        root_closed = true;
                    }
                }
                Ok(Event::Eof) => break,
                Ok(_) => {}
                Err(error) => {
                    return Err(DiffError::Invalid(format!("xar toc: {error}")));
                }
            }
        }
        if !root_seen {
            return Err(DiffError::Invalid("xar toc: empty XML".to_string()));
        }
        if !stack.is_empty() || !frames.is_empty() || !root_closed {
            return Err(DiffError::Invalid("xar toc: unbalanced XML".to_string()));
        }
        if toc_count == 0 {
            return Err(DiffError::Invalid(
                "xar toc: missing toc element".to_string(),
            ));
        }

        let mut heap_used_end = 0usize;
        let header_digest = XarDigest::from_header(checksum_alg)?;
        match header_digest {
            Some(digest) => {
                let checksum = toc_checksum.as_ref().ok_or_else(|| {
                    DiffError::Invalid("xar: missing table of contents checksum".to_string())
                })?;
                let style_digest = XarDigest::from_style(&checksum.style)?;
                if style_digest != Some(digest) {
                    return Err(DiffError::Invalid(format!(
                        "xar: table of contents checksum style {:?} does not match header algorithm {}",
                        checksum.style,
                        digest.name()
                    )));
                }
                let offset = usize::try_from(checksum.offset).map_err(|_| {
                    DiffError::Invalid(
                        "xar: table of contents checksum offset overflow".to_string(),
                    )
                })?;
                let size = usize::try_from(checksum.size).map_err(|_| {
                    DiffError::Invalid("xar: table of contents checksum size overflow".to_string())
                })?;
                if size != digest.len() {
                    return Err(DiffError::Invalid(format!(
                        "xar: table of contents checksum size {size} does not match {}",
                        digest.name()
                    )));
                }
                let end = offset.checked_add(size).ok_or_else(|| {
                    DiffError::Invalid("xar: table of contents checksum size overflow".to_string())
                })?;
                let expected = heap.get(offset..end).ok_or_else(|| {
                    DiffError::Invalid(
                        "xar: table of contents checksum exceeds archive heap".to_string(),
                    )
                })?;
                let actual = digest.digest(toc_compressed_slice);
                if actual != expected {
                    return Err(DiffError::Invalid(
                        "xar: table of contents checksum mismatch".to_string(),
                    ));
                }
                heap_used_end = heap_used_end.max(end);
            }
            None => {
                if let Some(checksum) = &toc_checksum
                    && XarDigest::from_style(&checksum.style)?.is_some()
                {
                    return Err(DiffError::Invalid(
                        "xar: table of contents checksum style without header algorithm"
                            .to_string(),
                    ));
                }
            }
        }

        let mut entries = BTreeMap::new();
        let mut truncated = false;
        for spec in specs {
            match spec.kind.as_str() {
                "symlink" => {
                    if entries.len() >= self.options.max_zip_entries {
                        truncated = true;
                        ctx.omit();
                        break;
                    }
                    let data = format!("symlink -> {}", spec.link).into_bytes();
                    if !ctx.charge_expanded(label, data.len()) {
                        truncated = true;
                        break;
                    }
                    insert_archive_entry(&mut entries, spec.path.clone(), data, label, ctx);
                }
                "file" => {
                    if entries.len() >= self.options.max_zip_entries {
                        truncated = true;
                        ctx.omit();
                        break;
                    }
                    let data_spec = spec.data.unwrap_or_default();
                    let start = usize::try_from(data_spec.offset)
                        .map_err(|_| DiffError::Invalid("xar: offset overflow".to_string()))?;
                    let length = usize::try_from(data_spec.length)
                        .map_err(|_| DiffError::Invalid("xar: size overflow".to_string()))?;
                    let end = start
                        .checked_add(length)
                        .ok_or_else(|| DiffError::Invalid("xar: size overflow".to_string()))?;
                    let raw = heap.get(start..end).ok_or_else(|| {
                        DiffError::Invalid("xar: truncated heap data".to_string())
                    })?;
                    heap_used_end = heap_used_end.max(end);
                    if data_spec.size > self.options.max_file_bytes {
                        ctx.warn(format!(
                            "{}: xar entry {} exceeds the detailed-diff limit",
                            display_label(label),
                            spec.path
                        ));
                        ctx.omit();
                        continue;
                    }
                    if let Some(checksum) = &data_spec.archived_checksum {
                        xar_verify_checksum(checksum, raw, &spec.path, "archived")?;
                    }
                    let output_limit = data_spec.size;
                    let budget = ctx.budget.clone();
                    let Some(mut reservation) = budget.reserve(output_limit) else {
                        ctx.budget_exhausted(label);
                        truncated = true;
                        break;
                    };
                    let mut data = Vec::with_capacity(reserve_for_declared(output_limit));
                    let encoding = data_spec.encoding.to_ascii_lowercase();
                    if encoding.contains("gzip") {
                        // XAR's "application/x-gzip" payloads are zlib
                        // streams (RFC 1950), matching libarchive/xar.
                        let mut decoder = flate2::read::ZlibDecoder::new(raw);
                        read_bounded(&mut decoder, output_limit, &mut data).map_err(|error| {
                            DiffError::Invalid(format!("xar {}: {error}", spec.path))
                        })?;
                        if decoder.total_in() != raw.len() as u64 {
                            return Err(DiffError::Invalid(format!(
                                "xar {}: trailing data after compressed payload",
                                spec.path
                            )));
                        }
                    } else if encoding.contains("bzip2") {
                        let mut decoder = bzip2::read::BzDecoder::new(raw);
                        read_bounded(&mut decoder, output_limit, &mut data).map_err(|error| {
                            DiffError::Invalid(format!("xar {}: {error}", spec.path))
                        })?;
                        if decoder.total_in() != raw.len() as u64 {
                            return Err(DiffError::Invalid(format!(
                                "xar {}: trailing data after compressed payload",
                                spec.path
                            )));
                        }
                    } else if encoding.contains("xz") {
                        let mut decoder = liblzma::read::XzDecoder::new(raw);
                        read_bounded(&mut decoder, output_limit, &mut data).map_err(|error| {
                            DiffError::Invalid(format!("xar {}: {error}", spec.path))
                        })?;
                        if decoder.total_in() != raw.len() as u64 {
                            return Err(DiffError::Invalid(format!(
                                "xar {}: trailing data after compressed payload",
                                spec.path
                            )));
                        }
                    } else if encoding.contains("lzma") {
                        // lzma_rs writes through `Write`, so the bound is
                        // enforced by the destination instead.
                        let mut cursor = std::io::Cursor::new(raw);
                        let mut output = LimitedBuffer::new(output_limit);
                        lzma_rs::lzma_decompress(&mut cursor, &mut output).map_err(|error| {
                            DiffError::Invalid(format!("xar {}: {error}", spec.path))
                        })?;
                        if cursor.position() != raw.len() as u64 {
                            return Err(DiffError::Invalid(format!(
                                "xar {}: trailing data after compressed payload",
                                spec.path
                            )));
                        }
                        data = output.data;
                    } else {
                        if raw.len() as u64 > output_limit {
                            return Err(DiffError::Invalid(format!(
                                "xar {}: decoded size exceeds declared size",
                                spec.path
                            )));
                        }
                        data.extend_from_slice(raw);
                    }
                    if data.len() as u64 > self.options.max_file_bytes {
                        ctx.warn(format!(
                            "{}: xar entry {} expands beyond the detailed-diff limit",
                            display_label(label),
                            spec.path
                        ));
                        ctx.omit();
                        continue;
                    }
                    if data.len() as u64 != data_spec.size {
                        return Err(DiffError::Invalid(format!(
                            "xar {}: decoded size mismatch ({} != {})",
                            spec.path,
                            data.len(),
                            data_spec.size
                        )));
                    }
                    if let Some(checksum) = &data_spec.extracted_checksum {
                        xar_verify_checksum(checksum, &data, &spec.path, "extracted")?;
                    }
                    if !reservation.record(data.len() as u64) {
                        ctx.budget_exhausted(label);
                        truncated = true;
                        break;
                    }
                    insert_archive_entry(&mut entries, spec.path.clone(), data, label, ctx);
                }
                "ignored" => {
                    if let Some(data_spec) = spec.data {
                        let start = usize::try_from(data_spec.offset)
                            .map_err(|_| DiffError::Invalid("xar: offset overflow".to_string()))?;
                        let length = usize::try_from(data_spec.length)
                            .map_err(|_| DiffError::Invalid("xar: size overflow".to_string()))?;
                        let end = start
                            .checked_add(length)
                            .ok_or_else(|| DiffError::Invalid("xar: size overflow".to_string()))?;
                        if heap.get(start..end).is_none() {
                            return Err(DiffError::Invalid("xar: truncated heap data".to_string()));
                        }
                        heap_used_end = heap_used_end.max(end);
                    }
                }
                _ => {}
            }
        }

        if truncated {
            ctx.warn(format!(
                "{}: xar entry limit reached ({}); some entries were skipped",
                display_label(label),
                self.options.max_zip_entries
            ));
        } else if heap_used_end < heap.len() {
            return Err(DiffError::Invalid(
                "xar: trailing data after heap payloads".to_string(),
            ));
        }
        Ok(entries)
    }

    fn compare_cpio_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let left_stream = self.open_cpio_stream(left, label, ctx)?;
        let right_stream = self.open_cpio_stream(right, label, ctx)?;
        self.compare_stream_entries(label, &left_stream, &right_stream, "cpio", depth, ctx)
    }

    fn open_cpio_stream<'a>(
        &self,
        bytes: &'a [u8],
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<SliceStream<'a>> {
        struct PendingEntry {
            name: String,
            data: SliceData,
            size: u64,
            hardlink: Option<(usize, usize, usize)>,
        }
        let mut pending: Vec<PendingEntry> = Vec::new();
        let mut offset = 0usize;
        while offset + 110 <= bytes.len() {
            let header = &bytes[offset..offset + 110];
            let magic = &header[0..6];
            if magic != b"070701" && magic != b"070702" {
                if header.iter().all(|byte| *byte == 0) {
                    break;
                }
                return Err(DiffError::Invalid("cpio: invalid newc header".into()));
            }
            let mode = cpio_field(header, 14)?;
            let filesize = cpio_field(header, 54)?;
            let namesize = cpio_field(header, 94)?;
            if namesize == 0 {
                return Err(DiffError::Invalid("cpio: empty entry name".into()));
            }
            offset += 110;
            if namesize > bytes.len() - offset {
                return Err(DiffError::Invalid("cpio: truncated entry name".into()));
            }
            let name_bytes = &bytes[offset..offset + namesize];
            let name_end = name_bytes
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(namesize);
            let name = normalize_archive_path(&String::from_utf8_lossy(&name_bytes[..name_end]));
            offset = offset.saturating_add(namesize).saturating_add(3) & !3;
            if name == "TRAILER!!!" {
                break;
            }
            if filesize > bytes.len().saturating_sub(offset) {
                return Err(DiffError::Invalid("cpio: truncated entry data".into()));
            }
            let data_offset = offset;
            offset = offset.saturating_add(filesize).saturating_add(3) & !3;
            let file_type = mode & 0o170000;
            if file_type != 0o100000 && file_type != 0o120000 {
                continue;
            }
            if pending.len() >= self.options.max_zip_entries {
                ctx.warn(format!(
                    "{}: archive entry limit ({}) reached; some entries were skipped",
                    display_label(label),
                    self.options.max_zip_entries
                ));
                ctx.omit();
                break;
            }
            if filesize as u64 > self.options.max_file_bytes {
                ctx.warn(format!(
                    "{}: archive entry {name} is larger than the detailed-diff limit",
                    display_label(label)
                ));
                ctx.omit();
                continue;
            }
            let (data, size, hardlink) = if file_type == 0o120000 {
                let target = String::from_utf8_lossy(&bytes[data_offset..data_offset + filesize])
                    .trim_end_matches('\0')
                    .replace('\\', "/");
                let link = format!("symlink -> {target}").into_bytes();
                if link.len() as u64 > self.options.max_file_bytes {
                    ctx.warn(format!(
                        "{}: archive entry {name} exceeds the detailed-diff limit",
                        display_label(label)
                    ));
                    ctx.omit();
                    continue;
                }
                let size = link.len() as u64;
                (SliceData::Owned(link), size, None)
            } else {
                let ino = cpio_field(header, 6)?;
                let nlink = cpio_field(header, 38)?;
                let devmajor = cpio_field(header, 62)?;
                let devminor = cpio_field(header, 70)?;
                let hardlink = (nlink > 1).then_some((devmajor, devminor, ino));
                (
                    SliceData::Range(data_offset, filesize),
                    filesize as u64,
                    hardlink,
                )
            };
            pending.push(PendingEntry {
                name,
                data,
                size,
                hardlink,
            });
        }

        // Newc hardlinks store the payload in only one member of a link group;
        // share that payload with the empty siblings so every path compares its
        // real contents.
        let mut hardlink_targets: BTreeMap<(usize, usize, usize), (SliceData, u64)> =
            BTreeMap::new();
        for entry in &pending {
            if let Some(key) = entry.hardlink
                && entry.size > 0
            {
                hardlink_targets
                    .entry(key)
                    .or_insert_with(|| (entry.data.clone(), entry.size));
            }
        }
        let mut entries = BTreeMap::new();
        for entry in pending {
            let (data, size) = match entry.hardlink {
                Some(key) if entry.size == 0 => hardlink_targets
                    .get(&key)
                    .cloned()
                    .unwrap_or((entry.data, entry.size)),
                _ => (entry.data, entry.size),
            };
            insert_archive_entry(
                &mut entries,
                entry.name,
                SliceEntryMeta { data, size },
                label,
                ctx,
            );
        }
        Ok(SliceStream {
            source: SliceSource::Memory(bytes),
            entries,
            charged: Mutex::new(BTreeSet::new()),
            stamps: Mutex::new(BTreeMap::new()),
            stopped: AtomicBool::new(false),
            max_file_bytes: self.options.max_file_bytes,
            label: label.to_string(),
        })
    }

    fn compare_iso_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let left_entries = self.read_iso_entries(left, label, ctx)?;
        let right_entries = self.read_iso_entries(right, label, ctx)?;
        self.compare_archive_entries(label, &left_entries, &right_entries, "iso", depth, ctx)
    }

    fn read_iso_entries(
        &self,
        bytes: &[u8],
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let cursor = std::io::Cursor::new(bytes);
        let iso = iso9660::ISO9660::new(cursor)
            .map_err(|error| DiffError::Invalid(format!("iso: {error}")))?;
        let mut entries = BTreeMap::new();
        let mut records = 0usize;
        self.collect_iso_dir(&iso.root, "", &mut entries, label, ctx, 0, &mut records)?;
        Ok(entries)
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_iso_dir<T: iso9660::ISO9660Reader>(
        &self,
        dir: &iso9660::ISODirectory<T>,
        prefix: &str,
        entries: &mut BTreeMap<String, Vec<u8>>,
        label: &str,
        ctx: &mut Ctx,
        depth: usize,
        records: &mut usize,
    ) -> Result<()> {
        const MAX_ISO_DIRECTORY_RECORDS: usize = 100_000;
        if depth > 32 {
            ctx.warn(format!(
                "{}: ISO directory recursion limit reached",
                display_label(label)
            ));
            ctx.omit();
            return Ok(());
        }
        for entry in dir.contents() {
            *records += 1;
            if *records > MAX_ISO_DIRECTORY_RECORDS {
                ctx.warn(format!(
                    "{}: ISO directory record limit ({MAX_ISO_DIRECTORY_RECORDS}) reached; remaining entries were skipped",
                    display_label(label)
                ));
                ctx.omit();
                return Ok(());
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    ctx.warn(format!(
                        "{}: cannot read ISO directory entry: {error}",
                        display_label(label)
                    ));
                    continue;
                }
            };
            let name = entry.identifier();
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }
            let path = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            match entry {
                iso9660::DirectoryEntry::Directory(child) => {
                    self.collect_iso_dir(&child, &path, entries, label, ctx, depth + 1, records)?;
                }
                iso9660::DirectoryEntry::File(file) => {
                    if entries.len() >= self.options.max_zip_entries {
                        ctx.warn(format!(
                            "{}: archive entry limit ({}) reached; some entries were skipped",
                            display_label(label),
                            self.options.max_zip_entries
                        ));
                        ctx.omit();
                        return Ok(());
                    }
                    if file.size() as u64 > self.options.max_file_bytes {
                        ctx.warn(format!(
                            "{}: archive entry {path} is larger than the detailed-diff limit",
                            display_label(label)
                        ));
                        ctx.omit();
                        continue;
                    }
                    let declared = file.size() as u64;
                    let budget = ctx.budget.clone();
                    let Some(mut reservation) = budget.reserve(declared) else {
                        ctx.budget_exhausted(label);
                        return Ok(());
                    };
                    let mut data = Vec::with_capacity(reserve_for_declared(declared));
                    file.read()
                        .take(declared.saturating_add(1))
                        .read_to_end(&mut data)?;
                    if data.len() as u64 > declared {
                        ctx.warn(format!(
                            "{}: ISO entry {path} exceeds its declared size",
                            display_label(label)
                        ));
                        ctx.omit();
                        continue;
                    }
                    if !reservation.record(data.len() as u64) {
                        ctx.budget_exhausted(label);
                        return Ok(());
                    }
                    insert_archive_entry(entries, path, data, label, ctx);
                }
            }
        }
        Ok(())
    }

    fn compare_deb_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let left_stream = self.open_ar_stream(left, label, ctx)?;
        let right_stream = self.open_ar_stream(right, label, ctx)?;
        self.compare_stream_entries(label, &left_stream, &right_stream, "deb", depth, ctx)
    }

    fn compare_ar_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let left_stream = self.open_ar_stream(left, label, ctx)?;
        let right_stream = self.open_ar_stream(right, label, ctx)?;
        self.compare_stream_entries(label, &left_stream, &right_stream, "ar", depth, ctx)
    }

    fn open_ar_stream<'a>(
        &self,
        bytes: &'a [u8],
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<SliceStream<'a>> {
        const MAGIC: &[u8] = b"!<arch>\n";
        const HEADER_LEN: usize = 60;
        if !bytes.starts_with(MAGIC) {
            return Err(DiffError::Invalid("ar: invalid magic".into()));
        }

        let mut entries = BTreeMap::new();
        let mut long_names: Option<Vec<u8>> = None;
        let mut offset = MAGIC.len();
        while offset < bytes.len() {
            if bytes.len() - offset < HEADER_LEN {
                return Err(DiffError::Invalid("ar: truncated member header".into()));
            }
            let header = &bytes[offset..offset + HEADER_LEN];
            if &header[58..60] != b"`\n" {
                return Err(DiffError::Invalid("ar: invalid member header".into()));
            }
            let raw_name = String::from_utf8_lossy(&header[0..16]);
            let raw_name = raw_name.trim_end();
            let size = std::str::from_utf8(&header[48..58])
                .map_err(|_| DiffError::Invalid("ar: invalid member size".into()))?
                .trim()
                .parse::<usize>()
                .map_err(|_| DiffError::Invalid("ar: invalid member size".into()))?;
            offset += HEADER_LEN;
            if size > bytes.len() - offset {
                return Err(DiffError::Invalid("ar: member exceeds file size".into()));
            }
            let data_offset = offset;
            let data = &bytes[offset..offset + size];
            offset += size + (size & 1);

            if raw_name == "//" {
                long_names = Some(data.to_vec());
                continue;
            }
            if raw_name == "/" || raw_name == "/SYM64/" {
                // GNU ar symbol tables are metadata indexes, not archive
                // members; comparing them reports noise when offsets change.
                continue;
            }
            let name = if let Some(index) = raw_name
                .strip_prefix('/')
                .and_then(|rest| rest.parse::<usize>().ok())
            {
                let table = long_names
                    .as_deref()
                    .ok_or_else(|| DiffError::Invalid("ar: long name without name table".into()))?;
                let name_start = index;
                if name_start >= table.len() {
                    return Err(DiffError::Invalid("ar: long name out of range".into()));
                }
                let name_end = table[name_start..]
                    .iter()
                    .position(|byte| *byte == b'\n' || *byte == 0)
                    .map(|position| name_start + position)
                    .unwrap_or(table.len());
                String::from_utf8_lossy(&table[name_start..name_end])
                    .trim_end_matches('/')
                    .to_string()
            } else {
                raw_name.trim_end_matches('/').to_string()
            };
            let (name, data_offset, data_len) = if let Some(length) = raw_name
                .strip_prefix("#1/")
                .and_then(|rest| rest.trim().parse::<usize>().ok())
            {
                if length > data.len() {
                    return Err(DiffError::Invalid(
                        "ar: BSD name exceeds member size".into(),
                    ));
                }
                let name = String::from_utf8_lossy(&data[..length])
                    .trim_end_matches('\0')
                    .to_string();
                (name, data_offset + length, data.len() - length)
            } else {
                (name, data_offset, data.len())
            };
            let name = normalize_archive_path(&name);
            if name.is_empty() || name.starts_with("__.SYMDEF") {
                continue;
            }
            if entries.len() >= self.options.max_zip_entries {
                ctx.warn(format!(
                    "{}: archive entry limit ({}) reached; some entries were skipped",
                    display_label(label),
                    self.options.max_zip_entries
                ));
                ctx.omit();
                break;
            }
            if data_len as u64 > self.options.max_file_bytes {
                ctx.warn(format!(
                    "{}: archive entry {name} is larger than the detailed-diff limit",
                    display_label(label)
                ));
                ctx.omit();
                continue;
            }
            insert_archive_entry(
                &mut entries,
                name,
                SliceEntryMeta {
                    data: SliceData::Range(data_offset, data_len),
                    size: data_len as u64,
                },
                label,
                ctx,
            );
        }
        Ok(SliceStream {
            source: SliceSource::Memory(bytes),
            entries,
            charged: Mutex::new(BTreeSet::new()),
            stamps: Mutex::new(BTreeMap::new()),
            stopped: AtomicBool::new(false),
            max_file_bytes: self.options.max_file_bytes,
            label: label.to_string(),
        })
    }

    fn compare_tar_bytes(
        &self,
        label: &str,
        left: &[u8],
        right: &[u8],
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let format = if left.starts_with(&[0x1f, 0x8b]) {
            "tar.gz"
        } else if left.starts_with(b"BZh") {
            "tar.bz2"
        } else if left.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0]) {
            "tar.xz"
        } else if left.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
            "tar.zst"
        } else if left.starts_with(&[0x04, 0x22, 0x4D, 0x18]) {
            "tar.lz4"
        } else {
            "tar"
        };
        let right_is_compressed = right.starts_with(&[0x1f, 0x8b])
            || right.starts_with(b"BZh")
            || right.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0])
            || right.starts_with(&[0x28, 0xB5, 0x2F, 0xFD])
            || right.starts_with(&[0x04, 0x22, 0x4D, 0x18]);
        if format == "tar" && !right_is_compressed {
            let left_stream = self.open_tar_stream(left, label, ctx)?;
            let right_stream = self.open_tar_stream(right, label, ctx)?;
            return self.compare_stream_entries(
                label,
                &left_stream,
                &right_stream,
                format,
                depth,
                ctx,
            );
        }
        let left_entries = self.read_tar_entries(left, label, ctx)?;
        let right_entries = self.read_tar_entries(right, label, ctx)?;
        self.compare_archive_entries(label, &left_entries, &right_entries, format, depth, ctx)
    }

    fn open_tar_stream<'a>(
        &self,
        bytes: &'a [u8],
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<SliceStream<'a>> {
        self.build_tar_stream(
            std::io::Cursor::new(bytes),
            SliceSource::Memory(bytes),
            bytes.len() as u64,
            label,
            ctx,
        )
    }

    fn open_tar_file_stream(
        &self,
        file: fs::File,
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<SliceStream<'static>> {
        let length = file.metadata()?.len();
        let raw = file
            .try_clone()
            .map_err(|error| DiffError::Invalid(format!("tar file clone: {error}")))?;
        self.build_tar_stream(
            file,
            SliceSource::File(Mutex::new(SliceFileCache::new(raw))),
            length,
            label,
            ctx,
        )
    }

    fn build_tar_stream<'a, R: Read + Seek>(
        &self,
        reader: R,
        source: SliceSource<'a>,
        archive_length: u64,
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<SliceStream<'a>> {
        let mut archive = tar::Archive::new(reader);
        let mut entries = BTreeMap::new();
        let mut precharged = BTreeSet::new();
        let mut count = 0usize;
        for entry in archive.entries_with_seek()? {
            let mut entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    ctx.warn(format!(
                        "{}: cannot read tar entry: {error}",
                        display_label(label)
                    ));
                    ctx.omit();
                    continue;
                }
            };
            let entry_type = entry.header().entry_type();
            if !entry_type.is_file() && !entry_type.is_symlink() && !entry_type.is_hard_link() {
                continue;
            }
            if count >= self.options.max_zip_entries {
                ctx.warn(format!(
                    "{}: archive entry limit ({}) reached; some entries were skipped",
                    display_label(label),
                    self.options.max_zip_entries
                ));
                ctx.omit();
                break;
            }
            count += 1;
            let name = match entry.path() {
                Ok(path) => normalize_archive_path(&path.to_string_lossy()),
                Err(error) => {
                    ctx.warn(format!(
                        "{}: invalid tar entry path: {error}",
                        display_label(label)
                    ));
                    ctx.omit();
                    continue;
                }
            };
            let size = entry.header().size().unwrap_or(0);
            if size > self.options.max_file_bytes {
                ctx.warn(format!(
                    "{}: archive entry {name} is larger than the detailed-diff limit",
                    display_label(label)
                ));
                ctx.omit();
                continue;
            }
            if entry_type.is_gnu_sparse() {
                // Sparse payload bytes are not a contiguous range; materialise
                // only this entry rather than returning a wrong slice. The
                // logical size can be much larger than the stored tar entry
                // size, so bound the expanded read as well.
                let budget = ctx.budget.clone();
                let Some(mut reservation) = budget.reserve(size) else {
                    ctx.budget_exhausted(label);
                    break;
                };
                let mut data = Vec::with_capacity(reserve_for_declared(size));
                let mut limited = (&mut entry).take(size.saturating_add(1));
                limited.read_to_end(&mut data).map_err(|error| {
                    DiffError::Invalid(format!("tar sparse entry {name}: {error}"))
                })?;
                if data.len() as u64 > size {
                    ctx.warn(format!(
                        "{}: tar sparse entry {name} exceeds its declared size",
                        display_label(label)
                    ));
                    ctx.omit();
                    continue;
                }
                if !reservation.record(data.len() as u64) {
                    ctx.budget_exhausted(label);
                    break;
                }
                precharged.insert(name.clone());
                insert_archive_entry(
                    &mut entries,
                    name,
                    SliceEntryMeta {
                        size: data.len() as u64,
                        data: SliceData::Owned(data),
                    },
                    label,
                    ctx,
                );
                continue;
            }
            if entry_type.is_symlink() || entry_type.is_hard_link() {
                let target = entry
                    .link_name()
                    .ok()
                    .flatten()
                    .map(|target| target.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                let kind = if entry_type.is_symlink() {
                    "symlink"
                } else {
                    "hardlink"
                };
                let link = format!("{kind} -> {target}").into_bytes();
                insert_archive_entry(
                    &mut entries,
                    name,
                    SliceEntryMeta {
                        data: SliceData::Owned(link.clone()),
                        size: link.len() as u64,
                    },
                    label,
                    ctx,
                );
                continue;
            }
            let offset = usize::try_from(entry.raw_file_position()).map_err(|_| {
                DiffError::Invalid("tar: entry payload offset does not fit in memory".into())
            })?;
            let size = usize::try_from(size).map_err(|_| {
                DiffError::Invalid("tar: entry payload size does not fit in memory".into())
            })?;
            let end = offset
                .checked_add(size)
                .ok_or_else(|| DiffError::Invalid("tar: entry payload offset overflow".into()))?;
            if u64::try_from(end).map_or(true, |end| end > archive_length) {
                return Err(DiffError::Invalid(
                    "tar: entry payload exceeds archive size".into(),
                ));
            }
            insert_archive_entry(
                &mut entries,
                name,
                SliceEntryMeta {
                    data: SliceData::Range(offset, size),
                    size: size as u64,
                },
                label,
                ctx,
            );
        }
        Ok(SliceStream {
            source,
            entries,
            charged: Mutex::new(precharged),
            stamps: Mutex::new(BTreeMap::new()),
            stopped: AtomicBool::new(false),
            max_file_bytes: self.options.max_file_bytes,
            label: label.to_string(),
        })
    }

    fn try_compare_tar_files(
        &self,
        left: &Path,
        right: &Path,
        label: &str,
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<Option<DiffNode>> {
        let mut left_file = fs::File::open(left)?;
        let mut right_file = fs::File::open(right)?;
        let mut left_header = [0u8; 512];
        let mut right_header = [0u8; 512];
        if left_file.read_exact(&mut left_header).is_err()
            || right_file.read_exact(&mut right_header).is_err()
        {
            return Ok(None);
        }
        left_file.seek(SeekFrom::Start(0))?;
        right_file.seek(SeekFrom::Start(0))?;
        if &left_header[257..262] != b"ustar" || &right_header[257..262] != b"ustar" {
            return Ok(None);
        }
        let mut local = Ctx::child(ctx.excludes.clone(), ctx.budget.clone());
        let (left_result, right_result) = if self.options.jobs > 1 {
            let mut left_local = Ctx::child(ctx.excludes.clone(), ctx.budget.clone());
            let mut right_local = Ctx::child(ctx.excludes.clone(), ctx.budget.clone());
            let results = crate::parallel::join(
                || self.open_tar_file_stream(left_file, label, &mut left_local),
                || self.open_tar_file_stream(right_file, label, &mut right_local),
            );
            local.merge(left_local);
            local.merge(right_local);
            results
        } else {
            let left = self.open_tar_file_stream(left_file, label, &mut local);
            let right = self.open_tar_file_stream(right_file, label, &mut local);
            (left, right)
        };
        let (Ok(left_stream), Ok(right_stream)) = (left_result, right_result) else {
            return Ok(None);
        };
        let Ok(node) = self.compare_stream_entries(
            label,
            &left_stream,
            &right_stream,
            "tar",
            depth,
            &mut local,
        ) else {
            return Ok(None);
        };
        let omitted = local.omitted > 0;
        ctx.merge(local);
        Ok(Some(complete_unless(node, omitted)))
    }
    fn equal_archive_pair(&self, key: &str, kind: FileKind, ctx: &mut Ctx) -> DiffNode {
        let node = equal_node(key, kind, "contents are byte-identical");
        record_file_result(&node, ctx);
        node
    }

    fn compare_archive_pair(
        &self,
        key: &str,
        left_data: &[u8],
        right_data: &[u8],
        renamed_from: Option<&str>,
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        if is_arsc_name(key) {
            let mut node =
                self.compare_bytes_guarded(key, left_data, right_data, ctx, "arsc", |local| {
                    self.compare_arsc_bytes(key, left_data, right_data, local)
                })?;
            if let Some(renamed) = renamed_from {
                node.label = renamed.to_string();
                node.renamed_from = Some(key.to_string());
                node.status = DiffStatus::Different;
            }
            ctx.summary.files_compared += 1;
            if node.status == DiffStatus::Equal {
                ctx.summary.files_equal += 1;
            } else {
                ctx.summary.files_changed += 1;
            }
            return Ok(node);
        }
        if left_data == right_data {
            let kind = detect_bytes(key, left_data);
            let needs_decompile = self
                .options
                .decompile
                .as_ref()
                .is_some_and(|options| options.allow_native)
                && kind == FileKind::Executable;
            if !needs_decompile {
                let mut node = self.equal_archive_pair(key, kind, ctx);
                if let Some(renamed) = renamed_from {
                    node.label = renamed.to_string();
                    node.renamed_from = Some(key.to_string());
                    node.status = DiffStatus::Different;
                    ctx.summary.files_equal = ctx.summary.files_equal.saturating_sub(1);
                    ctx.summary.files_changed += 1;
                }
                return Ok(node);
            }
        }
        let left_kind = detect_bytes(key, left_data);
        let right_kind = detect_bytes(key, right_data);
        let mut node = self.compare_bytes_internal(
            key,
            key,
            left_data,
            right_data,
            left_kind,
            right_kind,
            depth + 1,
            ctx,
        )?;
        if let Some(options) = &self.options.decompile
            && options.allow_native
            && left_kind == FileKind::Executable
            && right_kind == FileKind::Executable
        {
            let mut disassembly = crate::disassembly::DisassemblyOptions::new(
                options.objdump.clone(),
                self.options.context,
                self.options.max_hunks,
            );
            disassembly.max_lines = options.max_lines;
            let decompiled = crate::panic_guard::catch_silent(|| {
                crate::disassembly::compare_bytes(left_data, right_data, &disassembly)
            })
            .unwrap_or_else(|()| Err("native disassembly panicked".to_string()));
            match decompiled {
                Ok(decompiled) => node = node.with_decompiled(decompiled),
                Err(error) => ctx.warn(format!("{key}: decompilation failed ({error})")),
            }
        }
        if let Some(renamed) = renamed_from {
            node.label = renamed.to_string();
            node.renamed_from = Some(key.to_string());
            node.status = DiffStatus::Different;
        }
        ctx.summary.files_compared += 1;
        if node.status == DiffStatus::Equal {
            ctx.summary.files_equal += 1;
        } else {
            ctx.summary.files_changed += 1;
        }
        Ok(node)
    }

    fn one_sided_archive_node(
        &self,
        key: &str,
        side: PresenceSide,
        data: &[u8],
        ctx: &mut Ctx,
    ) -> DiffNode {
        self.one_sided_archive_stamp(key, side, detect_bytes(key, data), data.len() as u64, ctx)
    }

    fn one_sided_archive_stamp(
        &self,
        key: &str,
        side: PresenceSide,
        kind: FileKind,
        size: u64,
        ctx: &mut Ctx,
    ) -> DiffNode {
        match side {
            PresenceSide::LeftOnly => ctx.summary.files_removed += 1,
            PresenceSide::RightOnly => ctx.summary.files_added += 1,
        }
        DiffNode::new(
            key,
            DiffStatus::Different,
            DiffBody::OneSided(OneSidedInfo { side, kind, size }),
        )
    }

    fn compare_archive_entries(
        &self,
        label: &str,
        left_entries: &BTreeMap<String, Vec<u8>>,
        right_entries: &BTreeMap<String, Vec<u8>>,
        format: &str,
        depth: usize,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let left_only: Vec<String> = left_entries
            .keys()
            .filter(|key| !right_entries.contains_key(*key))
            .cloned()
            .collect();
        let right_only: Vec<String> = right_entries
            .keys()
            .filter(|key| !left_entries.contains_key(*key))
            .cloned()
            .collect();
        let renames = detect_archive_renames(&left_only, &right_only, left_entries, right_entries);
        let renamed_right: BTreeSet<&str> = renames.values().map(String::as_str).collect();
        let keys: Vec<&str> = merged_key_refs(left_entries, right_entries)
            .into_iter()
            .filter(|key| !renamed_right.contains(*key))
            .collect();
        let comparison = self.compare_entry_sets(
            label,
            keys,
            self.options.max_zip_entries,
            "archive",
            ctx,
            |key, local| {
                let right_data = right_entries.get(key).or_else(|| {
                    renames
                        .get(key)
                        .and_then(|renamed| right_entries.get(renamed))
                });
                let total = left_entries.get(key).map_or(0, Vec::len) as u64
                    + right_data.map_or(0, Vec::len) as u64;
                let entry_progress = self.entry_progress(key, total);
                if let Some(progress) = &entry_progress {
                    progress.handle().add_entry_bytes(total);
                }
                match (left_entries.get(key), right_data) {
                    (Some(left_data), Some(right_data)) => self.compare_archive_pair(
                        key,
                        left_data,
                        right_data,
                        renames.get(key).map(String::as_str),
                        depth,
                        local,
                    ),
                    (Some(left_data), None) => Ok(self.one_sided_archive_node(
                        key,
                        PresenceSide::LeftOnly,
                        left_data,
                        local,
                    )),
                    (None, Some(right_data)) => Ok(self.one_sided_archive_node(
                        key,
                        PresenceSide::RightOnly,
                        right_data,
                        local,
                    )),
                    (None, None) => Ok(DiffNode::new(
                        key,
                        DiffStatus::Equal,
                        DiffBody::Equal(EqualInfo {
                            kind: FileKind::Unknown,
                            note: "missing on both sides".to_string(),
                        }),
                    )),
                }
            },
        )?;

        let node = DiffNode::new(
            label,
            entries_status(&comparison.entries),
            DiffBody::Archive(ArchiveDiff {
                format: format.to_string(),
                entries: comparison.entries,
                total_entries: comparison.total_entries,
                truncated: comparison.truncated,
            }),
        );
        Ok(complete_unless(node, comparison.truncated))
    }

    fn decompress_gzip(&self, bytes: &[u8], label: &str, ctx: &mut Ctx) -> Decompressed {
        let decoder = flate2::read::MultiGzDecoder::new(std::io::Cursor::new(bytes));
        self.read_decompressed(decoder, label, "gzip", ctx)
    }

    fn decompress_zstd(&self, bytes: &[u8], label: &str, ctx: &mut Ctx) -> Decompressed {
        let decoder = match zstd::stream::read::Decoder::new(std::io::Cursor::new(bytes)) {
            Ok(decoder) => decoder,
            Err(error) => {
                ctx.warn(format!(
                    "{}: could not decompress zstd ({error}); falling back to binary",
                    display_label(label)
                ));
                return Decompressed::Invalid;
            }
        };
        self.read_decompressed(decoder, label, "zstd", ctx)
    }

    fn decompress_lz4(&self, bytes: &[u8], label: &str, ctx: &mut Ctx) -> Decompressed {
        let decoder = lz4_flex::frame::FrameDecoder::new(std::io::Cursor::new(bytes));
        self.read_decompressed(decoder, label, "lz4", ctx)
    }

    fn decompress_bzip2(&self, bytes: &[u8], label: &str, ctx: &mut Ctx) -> Decompressed {
        let decoder = bzip2::read::MultiBzDecoder::new(std::io::Cursor::new(bytes));
        self.read_decompressed(decoder, label, "bzip2", ctx)
    }

    fn decompress_xz(&self, bytes: &[u8], label: &str, ctx: &mut Ctx) -> Decompressed {
        let decoder = liblzma::read::XzDecoder::new_multi_decoder(std::io::Cursor::new(bytes));
        self.read_decompressed(decoder, label, "xz", ctx)
    }

    fn decompress_lzma(&self, bytes: &[u8], label: &str, ctx: &mut Ctx) -> Decompressed {
        let result = crate::diff::compression_extra::decompress_lzma_with_budget(
            bytes,
            self.options.max_file_bytes,
            &ctx.budget,
        );
        self.finish_extra_decompression(result, label, "lzma", ctx)
    }

    fn decompress_snappy(&self, bytes: &[u8], label: &str, ctx: &mut Ctx) -> Decompressed {
        let result = crate::diff::compression_extra::decompress_snappy_framed_with_budget(
            bytes,
            self.options.max_file_bytes,
            &ctx.budget,
        );
        self.finish_extra_decompression(result, label, "snappy", ctx)
    }

    fn finish_extra_decompression(
        &self,
        result: std::result::Result<Vec<u8>, String>,
        label: &str,
        format: &str,
        ctx: &mut Ctx,
    ) -> Decompressed {
        match result {
            Ok(data) => {
                // The decoder already charged each chunk against the budget
                // before materializing it.
                Decompressed::Data(data)
            }
            Err(error) => {
                if error.contains("expanded-bytes budget exhausted") {
                    ctx.budget_exhausted(label);
                    Decompressed::Limit
                } else if error.contains("limit") || error.contains("exceeds") {
                    ctx.warn(format!(
                        "{}: decompressed {format} exceeds the detailed-diff limit",
                        display_label(label)
                    ));
                    Decompressed::Limit
                } else {
                    ctx.warn(format!(
                        "{}: could not decompress {format} ({error}); falling back to binary",
                        display_label(label)
                    ));
                    Decompressed::Invalid
                }
            }
        }
    }

    fn read_decompressed<R: Read>(
        &self,
        decoder: R,
        label: &str,
        format: &str,
        ctx: &mut Ctx,
    ) -> Decompressed {
        let mut data = Vec::new();
        let mut limited = decoder.take(limit_plus_one(self.options.max_file_bytes));
        let mut scratch = [0u8; 64 * 1024];
        loop {
            let remaining =
                limit_plus_one(self.options.max_file_bytes).saturating_sub(data.len() as u64);
            if remaining == 0 {
                break;
            }
            let take = remaining.min(scratch.len() as u64) as usize;
            let read = match limited.read(&mut scratch[..take]) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) => {
                    ctx.warn(format!(
                        "{}: could not decompress {format} ({error}); falling back to binary",
                        display_label(label)
                    ));
                    return Decompressed::Invalid;
                }
            };
            if (data.len() as u64).saturating_add(read as u64) > self.options.max_file_bytes {
                ctx.warn(format!(
                    "{}: decompressed {format} exceeds the detailed-diff limit",
                    display_label(label)
                ));
                return Decompressed::Limit;
            }
            // Charge each small chunk before growing the output buffer so a
            // large stream cannot be materialized before the budget is checked.
            if !ctx.charge_expanded(label, read) {
                return Decompressed::Limit;
            }
            data.extend_from_slice(&scratch[..read]);
        }
        Decompressed::Data(data)
    }

    fn read_tar_entries(
        &self,
        bytes: &[u8],
        label: &str,
        ctx: &mut Ctx,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let reader: Box<dyn Read> = if bytes.starts_with(&[0x1f, 0x8b]) {
            Box::new(flate2::read::MultiGzDecoder::new(std::io::Cursor::new(
                bytes,
            )))
        } else if bytes.starts_with(b"BZh") {
            Box::new(bzip2::read::MultiBzDecoder::new(std::io::Cursor::new(
                bytes,
            )))
        } else if bytes.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0]) {
            Box::new(liblzma::read::XzDecoder::new_multi_decoder(
                std::io::Cursor::new(bytes),
            ))
        } else if bytes.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
            Box::new(
                zstd::stream::read::Decoder::new(std::io::Cursor::new(bytes))
                    .map_err(|error| DiffError::Invalid(format!("tar.zst: {error}")))?,
            )
        } else if bytes.starts_with(&[0x04, 0x22, 0x4D, 0x18]) {
            Box::new(lz4_flex::frame::FrameDecoder::new(std::io::Cursor::new(
                bytes,
            )))
        } else {
            Box::new(std::io::Cursor::new(bytes))
        };
        let mut archive = tar::Archive::new(reader);
        let mut entries = BTreeMap::new();
        let mut count = 0usize;
        let mut stopped = false;

        for entry in archive.entries()? {
            let mut entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    ctx.warn(format!(
                        "{}: cannot read tar entry: {err}",
                        display_label(label)
                    ));
                    ctx.omit();
                    stopped = true;
                    break;
                }
            };
            let entry_type = entry.header().entry_type();
            if !entry_type.is_file() && !entry_type.is_symlink() && !entry_type.is_hard_link() {
                continue;
            }
            if count >= self.options.max_zip_entries {
                ctx.warn(format!(
                    "{}: archive entry limit ({}) reached; some entries were skipped",
                    display_label(label),
                    self.options.max_zip_entries
                ));
                ctx.omit();
                stopped = true;
                break;
            }
            count += 1;

            let name = match entry.path() {
                Ok(path) => normalize_archive_path(&path.to_string_lossy()),
                Err(err) => {
                    ctx.warn(format!(
                        "{}: invalid tar entry path: {err}",
                        display_label(label)
                    ));
                    ctx.omit();
                    continue;
                }
            };
            let size = entry.header().size().unwrap_or(0);
            if size > self.options.max_file_bytes {
                ctx.warn(format!(
                    "{}: archive entry {name} is larger than the detailed-diff limit",
                    display_label(label)
                ));
                ctx.omit();
                continue;
            }

            if entry_type.is_symlink() || entry_type.is_hard_link() {
                let target = entry
                    .link_name()
                    .ok()
                    .flatten()
                    .map(|target| target.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                let kind = if entry_type.is_symlink() {
                    "symlink"
                } else {
                    "hardlink"
                };
                let link = format!("{kind} -> {target}").into_bytes();
                if !ctx.charge_expanded(label, link.len()) {
                    stopped = true;
                    break;
                }
                insert_archive_entry(&mut entries, name, link, label, ctx);
                continue;
            }

            let budget = ctx.budget.clone();
            let Some(mut reservation) = budget.reserve(size) else {
                ctx.budget_exhausted(label);
                stopped = true;
                break;
            };
            let mut data = Vec::with_capacity(reserve_for_declared(size));
            let mut limited = (&mut entry).take(size.saturating_add(1));
            if let Err(err) = limited.read_to_end(&mut data) {
                ctx.warn(format!(
                    "{}: cannot read tar entry {name}: {err}",
                    display_label(label)
                ));
                ctx.omit();
                stopped = true;
                break;
            }
            if data.len() as u64 > size {
                ctx.warn(format!(
                    "{}: tar entry {name} exceeds its declared size",
                    display_label(label)
                ));
                ctx.omit();
                continue;
            }
            if !reservation.record(data.len() as u64) {
                ctx.budget_exhausted(label);
                stopped = true;
                break;
            }
            insert_archive_entry(&mut entries, name, data, label, ctx);
        }

        // tar readers stop at the first end-of-archive block without reading
        // the rest of the stream. Drain a bounded amount so a truncated or
        // corrupted compressed stream (checksums/trailers) is detected instead
        // of being reported as a complete archive. The cap prevents a bomb
        // hidden after the end marker from being decompressed without bound.
        if !stopped {
            let mut reader = archive.into_inner();
            let mut remaining: u64 = 1024 * 1024;
            let mut sink = [0u8; 8192];
            while remaining > 0 {
                let take = (sink.len() as u64).min(remaining) as usize;
                match reader.read(&mut sink[..take]) {
                    Ok(0) => break,
                    Ok(read) => remaining -= read as u64,
                    Err(err) => {
                        ctx.warn(format!(
                            "{}: cannot finish reading tar stream: {err}",
                            display_label(label)
                        ));
                        ctx.omit();
                        break;
                    }
                }
            }
        }

        Ok(entries)
    }

    fn build_excludes(&self) -> Result<Option<GlobSet>> {
        if self.options.excludes.is_empty() {
            return Ok(None);
        }
        let mut builder = GlobSetBuilder::new();
        for pattern in &self.options.excludes {
            let glob = Glob::new(pattern).map_err(|error| {
                DiffError::Invalid(format!("invalid exclude glob {pattern:?}: {error}"))
            })?;
            builder.add(glob);
        }
        Ok(Some(builder.build().map_err(|error| {
            DiffError::Invalid(format!("exclude glob: {error}"))
        })?))
    }

    fn collect_files(&self, root: &Path, ctx: &mut Ctx) -> Result<WalkedFiles> {
        let mut walked = WalkedFiles::default();
        // The walk is sorted so that a scan stopped at the entry limit picks
        // the same entries on every platform and every run; without the sort
        // the selection would follow the filesystem's readdir order.
        let walker = walkdir::WalkDir::new(root)
            .follow_links(false)
            .sort_by_file_name()
            .max_depth(self.options.max_depth);

        for entry in walker {
            match entry {
                Ok(entry) => {
                    let is_dir = entry.file_type().is_dir();
                    if is_dir {
                        if entry.depth() == 0 {
                            continue;
                        }
                        let Some(key) = self.relative_key(entry.path(), root, ctx) else {
                            continue;
                        };
                        // walkdir does not descend into a directory that sits
                        // at the depth limit, so its contents are never seen.
                        if entry.depth() >= self.options.max_depth {
                            walked.dirs.insert(key.clone(), true);
                            walked.unscanned.push(key);
                        } else {
                            walked.dirs.insert(key, true);
                        }
                        continue;
                    }
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    if let Some(key) = self.relative_key(entry.path(), root, ctx) {
                        // Check before inserting: a tree with exactly
                        // `max_dir_entries` files is complete, so the scan may
                        // only report truncation after seeing one more
                        // comparable file. The walk still stops at that file
                        // instead of enumerating the rest.
                        if walked.files.len() >= self.options.max_dir_entries {
                            walked.scan_truncated = true;
                            break;
                        }
                        walked.files.insert(key, entry.into_path());
                    }
                }
                Err(err) => {
                    // An unreadable subtree is not an empty subtree. Mark the
                    // scan incomplete so an EQUAL verdict exits 3 instead of
                    // silently claiming the unread files matched.
                    walked.scan_truncated = true;
                    ctx.warn(format!("{}: directory walk error: {err}", root.display()));
                }
            }
        }

        // A directory is empty when no file or subdirectory has it as an
        // ancestor. Unscanned deep directories are unknown, not empty.
        let mut non_empty: BTreeSet<String> = BTreeSet::new();
        for key in walked.files.keys().chain(walked.dirs.keys()) {
            let mut parts = key.split('/').peekable();
            let mut prefix = String::new();
            while let Some(part) = parts.next() {
                if parts.peek().is_none() {
                    break;
                }
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                non_empty.insert(prefix.clone());
            }
        }
        for (dir, empty) in &mut walked.dirs {
            *empty = !non_empty.contains(dir) && !walked.unscanned.iter().any(|key| key == dir);
        }

        Ok(walked)
    }

    /// Normalizes a walked path to the `/`-separated key used in reports and
    /// applies the exclude patterns; `None` means the entry is excluded.
    fn relative_key(&self, path: &Path, root: &Path, ctx: &Ctx) -> Option<String> {
        let relative = path.strip_prefix(root).ok()?;
        let relative = relative.to_string_lossy();
        let key = if relative.contains('\\') {
            relative.replace('\\', "/")
        } else {
            relative.into_owned()
        };
        if let Some(excludes) = &ctx.excludes
            && is_excluded(excludes, &key)
        {
            return None;
        }
        Some(key)
    }
}

/// One parsed comparison: everything a format parser needs to compare two
/// sides whose bytes are already materialized.
struct CompareArgs<'a> {
    pub label: &'a str,
    pub hint: &'a str,
    pub left: &'a [u8],
    pub right: &'a [u8],
    pub left_kind: FileKind,
    pub right_kind: FileKind,
    pub kind: FileKind,
    pub depth: usize,
}

/// A format parser registered with the engine's dispatcher.
///
/// Each parser handles one or more `FileKind`s. Adding a format means
/// implementing this trait and registering the parser in `parser_registry`;
/// the dispatcher, the depth handling and the shared resource accounting
/// (`Ctx::charge_expanded`, `Ctx::omit`) stay untouched.
trait FormatParser: Sync + Send {
    /// The file kinds dispatched to this parser.
    fn kinds(&self) -> &'static [FileKind];

    /// Parser name, used by tests to pin the dispatch table and by panic
    /// fallback warnings.
    fn name(&self) -> &'static str;

    /// Compares the two sides. Implementations must charge any data they
    /// unpack through `ctx.charge_expanded` and record skipped entries through
    /// `ctx.omit`, so the shared resource budget and the completeness model
    /// stay accurate.
    fn compare_bytes(
        &self,
        engine: &DiffEngine,
        args: CompareArgs<'_>,
        ctx: &mut Ctx,
    ) -> Result<DiffNode>;
}

struct TextParser;

impl FormatParser for TextParser {
    fn kinds(&self) -> &'static [FileKind] {
        &[FileKind::Text]
    }

    fn name(&self) -> &'static str {
        "text"
    }

    fn compare_bytes(
        &self,
        engine: &DiffEngine,
        args: CompareArgs<'_>,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        let (label, hint) = (args.label, args.hint);
        // Plain line diffs do not need a tree-sitter grammar handle. Lazy mode
        // in particular should not initialize syntax parsers for text inputs
        // unless token/tree/graph or comment-ignoring mode actually asks.
        let needs_syntax = engine.options.mode != DiffMode::Text || engine.options.ignore_comments;
        let has_syntax = needs_syntax && tokens::language_for_name(hint).is_some();
        if has_syntax
            && matches!(engine.options.mode, DiffMode::Tree | DiffMode::Graph)
            && let Some(node) = engine.compare_tree_bytes(label, hint, args.left, args.right, ctx)
        {
            return Ok(node);
        }
        let token_mode = engine.options.mode == DiffMode::Token
            || (engine.options.mode == DiffMode::Text
                && engine.options.ignore_comments
                && has_syntax);
        if token_mode
            && let Some(node) = engine.compare_token_bytes(label, hint, args.left, args.right, ctx)
        {
            return Ok(node);
        }
        if engine.options.ignore_comments && !has_syntax {
            ctx.warn(format!(
                "{}: --ignore-comments is only supported for known source languages; using text diff",
                display_label(label)
            ));
        } else if engine.options.mode != DiffMode::Text && !has_syntax {
            ctx.warn(format!(
                "{}: no tree-sitter parser for this file type; using text diff",
                display_label(label)
            ));
        }
        Ok(engine.compare_text_bytes(label, args.left, args.right, "text", FileKind::Text, ctx))
    }
}

struct StructuredParser;

impl FormatParser for StructuredParser {
    fn kinds(&self) -> &'static [FileKind] {
        &[
            FileKind::Json,
            FileKind::Yaml,
            FileKind::Toml,
            FileKind::Ini,
            FileKind::Xml,
            FileKind::Html,
            FileKind::Plist,
            FileKind::Pickle,
            FileKind::Mo,
            FileKind::Wasm,
            FileKind::JavaClass,
            FileKind::Pyc,
            FileKind::LuaBytecode,
            FileKind::DotNetMetadata,
            FileKind::AndroidXml,
            FileKind::GitIndex,
            FileKind::Ico,
            FileKind::Psd,
            FileKind::Ora,
            FileKind::Xps,
            FileKind::Visio,
            FileKind::Exr,
            FileKind::SshPublicKey,
            FileKind::Structured,
            FileKind::Cbor,
            FileKind::MessagePack,
            FileKind::Protobuf,
            FileKind::Parquet,
            FileKind::Avro,
            FileKind::Orc,
            FileKind::ArrowIpc,
            FileKind::Hdf5,
            FileKind::DuckDb,
            FileKind::RedisRdb,
            FileKind::Lmdb,
            FileKind::BerkeleyDb,
            FileKind::RocksDbSstable,
            FileKind::Rtf,
            FileKind::Eml,
            FileKind::Msg,
            FileKind::Msi,
            FileKind::LegacyDoc,
            FileKind::LegacyPpt,
            FileKind::Epub,
            FileKind::Squashfs,
            FileKind::Snap,
            FileKind::AppImage,
            FileKind::Flatpak,
            FileKind::Dmg,
            FileKind::Msix,
            FileKind::Aab,
            FileKind::Ext4,
            FileKind::Rar,
            FileKind::Fat,
            FileKind::Ntfs,
            FileKind::Hfs,
            FileKind::Udf,
            FileKind::Exfat,
            FileKind::AndroidLp,
            FileKind::Wim,
            FileKind::Vhd,
            FileKind::Vhdx,
            FileKind::Vmdk,
            FileKind::Qcow2,
            FileKind::AndroidSparse,
            FileKind::Erofs,
            FileKind::JsonLines,
            FileKind::Properties,
            FileKind::Subtitle,
            FileKind::Markdown,
            FileKind::Bson,
            FileKind::Hcl,
            FileKind::Midi,
            FileKind::Numpy,
            FileKind::Safetensors,
            FileKind::Gguf,
            FileKind::Onnx,
            FileKind::PyTorch,
            FileKind::Tflite,
            FileKind::FlatBuffers,
            FileKind::Glb,
            FileKind::Dicom,
            FileKind::Fits,
            FileKind::Matlab,
            FileKind::Certificate,
            FileKind::Pdb,
            FileKind::Regf,
            FileKind::Lnk,
            FileKind::Evtx,
        ]
    }

    fn name(&self) -> &'static str {
        "structured"
    }

    fn compare_bytes(
        &self,
        engine: &DiffEngine,
        args: CompareArgs<'_>,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        Ok(engine.compare_structured_bytes(
            args.label,
            args.hint,
            args.left,
            args.right,
            args.left_kind,
            args.right_kind,
            ctx,
        ))
    }
}

/// One parser per leaf format whose comparison is a single call.
macro_rules! leaf_parser {
    ($struct_name:ident, $kind:ident, $parser_name:literal, $call:ident) => {
        struct $struct_name;

        impl FormatParser for $struct_name {
            fn kinds(&self) -> &'static [FileKind] {
                &[FileKind::$kind]
            }

            fn name(&self) -> &'static str {
                $parser_name
            }

            fn compare_bytes(
                &self,
                engine: &DiffEngine,
                args: CompareArgs<'_>,
                ctx: &mut Ctx,
            ) -> Result<DiffNode> {
                Ok(engine.$call(args.label, args.left, args.right, ctx))
            }
        }
    };
}

leaf_parser!(NotebookParser, Notebook, "notebook", compare_notebook_bytes);
leaf_parser!(SqliteParser, Sqlite, "sqlite", compare_sqlite_bytes);
leaf_parser!(
    ExecutableParser,
    Executable,
    "executable",
    compare_executable_bytes
);
leaf_parser!(DexParser, Dex, "dex", compare_dex_bytes);
leaf_parser!(FontParser, Font, "font", compare_font_bytes);
leaf_parser!(ImageParser, Image, "image", compare_image_bytes);

struct TableParser;

impl FormatParser for TableParser {
    fn kinds(&self) -> &'static [FileKind] {
        &[FileKind::Csv]
    }

    fn name(&self) -> &'static str {
        "table"
    }

    fn compare_bytes(
        &self,
        engine: &DiffEngine,
        args: CompareArgs<'_>,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        Ok(engine.compare_table_bytes(args.label, args.left, args.right, args.hint, ctx))
    }
}

struct DocumentParser;

impl FormatParser for DocumentParser {
    fn kinds(&self) -> &'static [FileKind] {
        &[
            FileKind::Pdf,
            FileKind::Ofd,
            FileKind::Docx,
            FileKind::Pptx,
            FileKind::Odt,
            FileKind::Odp,
            FileKind::DocumentCross,
        ]
    }

    fn name(&self) -> &'static str {
        "document"
    }

    fn compare_bytes(
        &self,
        engine: &DiffEngine,
        args: CompareArgs<'_>,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        Ok(engine.compare_document_bytes(
            args.label,
            args.left,
            args.right,
            args.kind,
            args.left_kind,
            args.right_kind,
            ctx,
        ))
    }
}

struct WorkbookParser;

impl FormatParser for WorkbookParser {
    fn kinds(&self) -> &'static [FileKind] {
        &[FileKind::Xlsx]
    }

    fn name(&self) -> &'static str {
        "workbook"
    }

    fn compare_bytes(
        &self,
        engine: &DiffEngine,
        args: CompareArgs<'_>,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        Ok(engine.compare_workbook_bytes(args.label, args.left, args.right, args.hint, ctx))
    }
}

enum Decompressed {
    Data(Vec<u8>),
    /// A configured limit (per-entry or expanded-byte budget) stopped the
    /// decompression; the contents are unknown, not proven different.
    Limit,
    /// The stream itself is invalid.
    Invalid,
}

/// Nested compressed streams: unpack both sides (charging the budget) and
/// recurse one level deeper with the restored file name hint.
struct CompressionParser;

impl FormatParser for CompressionParser {
    fn kinds(&self) -> &'static [FileKind] {
        &[
            FileKind::Gzip,
            FileKind::Zstd,
            FileKind::Bzip2,
            FileKind::Xz,
            FileKind::Lz4,
            FileKind::Lzma,
            FileKind::Snappy,
        ]
    }

    fn name(&self) -> &'static str {
        "compression"
    }

    fn compare_bytes(
        &self,
        engine: &DiffEngine,
        args: CompareArgs<'_>,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        if !can_expand(args.depth, engine.options.max_depth) {
            return Ok(depth_limit_node(
                args.label,
                &format!("nested {} depth limit reached", args.kind.label()),
            ));
        }
        let (left_inner, right_inner) = match args.kind {
            FileKind::Gzip => (
                engine.decompress_gzip(args.left, args.label, ctx),
                engine.decompress_gzip(args.right, args.label, ctx),
            ),
            FileKind::Zstd => (
                engine.decompress_zstd(args.left, args.label, ctx),
                engine.decompress_zstd(args.right, args.label, ctx),
            ),
            FileKind::Bzip2 => (
                engine.decompress_bzip2(args.left, args.label, ctx),
                engine.decompress_bzip2(args.right, args.label, ctx),
            ),
            FileKind::Xz => (
                engine.decompress_xz(args.left, args.label, ctx),
                engine.decompress_xz(args.right, args.label, ctx),
            ),
            FileKind::Lz4 => (
                engine.decompress_lz4(args.left, args.label, ctx),
                engine.decompress_lz4(args.right, args.label, ctx),
            ),
            FileKind::Lzma => (
                engine.decompress_lzma(args.left, args.label, ctx),
                engine.decompress_lzma(args.right, args.label, ctx),
            ),
            FileKind::Snappy => (
                engine.decompress_snappy(args.left, args.label, ctx),
                engine.decompress_snappy(args.right, args.label, ctx),
            ),
            _ => unreachable!(),
        };
        let (left_inner, right_inner) = match (left_inner, right_inner) {
            (Decompressed::Data(left), Decompressed::Data(right)) => (left, right),
            (Decompressed::Limit, _) | (_, Decompressed::Limit) => {
                ctx.warn(format!(
                    "{}: decompressed contents were not compared because a limit was reached",
                    display_label(args.label)
                ));
                return Ok(DiffNode::new(
                    args.label,
                    DiffStatus::Equal,
                    DiffBody::Unsupported(UnsupportedInfo {
                        note: "decompressed contents not compared (limit reached)".to_string(),
                    }),
                )
                .with_completeness(ComparisonCompleteness::Truncated));
            }
            _ => {
                return Ok(engine.compare_binary_bytes(args.label, args.left, args.right, ctx));
            }
        };
        let inner_hint = strip_compression_suffix(args.kind, args.hint);
        let left_kind = detect_bytes(inner_hint, &left_inner);
        let right_kind = detect_bytes(inner_hint, &right_inner);
        engine.compare_bytes_internal(
            args.label,
            inner_hint,
            &left_inner,
            &right_inner,
            left_kind,
            right_kind,
            args.depth + 1,
            ctx,
        )
    }
}

/// Restores the pre-decompression hint so nested detection sees the original
/// file name (`.log.gz` -> `.log`; an `.ipk` payload unpacks a `package.tar`).
fn strip_compression_suffix(kind: FileKind, hint: &str) -> &str {
    if kind == FileKind::Gzip && hint.to_ascii_lowercase().ends_with(".ipk") {
        return "package.tar";
    }
    match kind {
        FileKind::Gzip => hint.strip_suffix(".gz").unwrap_or(hint),
        FileKind::Zstd => hint.strip_suffix(".zst").unwrap_or(hint),
        FileKind::Bzip2 => hint.strip_suffix(".bz2").unwrap_or(hint),
        FileKind::Xz => hint.strip_suffix(".xz").unwrap_or(hint),
        FileKind::Lz4 => hint.strip_suffix(".lz4").unwrap_or(hint),
        FileKind::Lzma => hint.strip_suffix(".lzma").unwrap_or(hint),
        FileKind::Snappy => hint
            .strip_suffix(".snappy")
            .or_else(|| hint.strip_suffix(".sz"))
            .unwrap_or(hint),
        _ => hint,
    }
}

/// Nested archives: enforce the depth gate, run the format's bounded reader
/// and fall back to a binary comparison when the archive cannot be read.
struct ArchiveParser;

impl FormatParser for ArchiveParser {
    fn kinds(&self) -> &'static [FileKind] {
        &[
            FileKind::Zip,
            FileKind::SevenZip,
            FileKind::Tar,
            FileKind::Deb,
            FileKind::Rpm,
            FileKind::Iso,
            FileKind::Cpio,
            FileKind::Cab,
            FileKind::Xar,
            FileKind::Ar,
        ]
    }

    fn name(&self) -> &'static str {
        "archive"
    }

    fn compare_bytes(
        &self,
        engine: &DiffEngine,
        args: CompareArgs<'_>,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        if !can_expand(args.depth, engine.options.max_depth) {
            return Ok(depth_limit_node(
                args.label,
                "nested archive depth limit reached",
            ));
        }
        let omitted_before = ctx.omitted;
        let result = match args.kind {
            FileKind::Zip => {
                engine.compare_zip_bytes(args.label, args.left, args.right, args.depth, ctx)
            }
            FileKind::SevenZip => {
                engine.compare_7z_bytes(args.label, args.left, args.right, args.depth, ctx)
            }
            FileKind::Tar => {
                engine.compare_tar_bytes(args.label, args.left, args.right, args.depth, ctx)
            }
            FileKind::Deb => {
                engine.compare_deb_bytes(args.label, args.left, args.right, args.depth, ctx)
            }
            FileKind::Rpm => {
                engine.compare_rpm_bytes(args.label, args.left, args.right, args.depth, ctx)
            }
            FileKind::Iso => {
                engine.compare_iso_bytes(args.label, args.left, args.right, args.depth, ctx)
            }
            FileKind::Cpio => {
                engine.compare_cpio_bytes(args.label, args.left, args.right, args.depth, ctx)
            }
            FileKind::Cab => {
                engine.compare_cab_bytes(args.label, args.left, args.right, args.depth, ctx)
            }
            FileKind::Xar => {
                engine.compare_xar_bytes(args.label, args.left, args.right, args.depth, ctx)
            }
            FileKind::Ar => {
                engine.compare_ar_bytes(args.label, args.left, args.right, args.depth, ctx)
            }
            _ => unreachable!(),
        };
        let node = match result {
            Ok(node) => node,
            Err(err) => {
                ctx.warn(format!(
                    "{}: could not read archive ({err}); falling back to binary",
                    display_label(args.label)
                ));
                engine.compare_binary_bytes(args.label, args.left, args.right, ctx)
            }
        };
        // Readers bump `omitted` when a per-entry limit or the resource budget
        // made them skip an entry; the archive is then only partially compared
        // even if every kept entry is equal.
        Ok(complete_unless(node, ctx.omitted > omitted_before))
    }
}

/// Everything without a semantic parser: byte comparison, plus the legacy
/// Office warning for the one kind that never had a reader.
struct BinaryParser;

impl FormatParser for BinaryParser {
    fn kinds(&self) -> &'static [FileKind] {
        &[
            FileKind::Office,
            FileKind::Audio,
            FileKind::Binary,
            FileKind::Unknown,
            FileKind::Directory,
        ]
    }

    fn name(&self) -> &'static str {
        "binary"
    }

    fn compare_bytes(
        &self,
        engine: &DiffEngine,
        args: CompareArgs<'_>,
        ctx: &mut Ctx,
    ) -> Result<DiffNode> {
        if args.kind == FileKind::Office {
            ctx.warn(format!(
                "{}: legacy Office format diff is not implemented; falling back to binary",
                display_label(args.label)
            ));
        }
        Ok(engine.compare_binary_bytes(args.label, args.left, args.right, ctx))
    }
}

static TEXT_PARSER: TextParser = TextParser;
static STRUCTURED_PARSER: StructuredParser = StructuredParser;
static NOTEBOOK_PARSER: NotebookParser = NotebookParser;
static SQLITE_PARSER: SqliteParser = SqliteParser;
static EXECUTABLE_PARSER: ExecutableParser = ExecutableParser;
static DEX_PARSER: DexParser = DexParser;
static FONT_PARSER: FontParser = FontParser;
static TABLE_PARSER: TableParser = TableParser;
static IMAGE_PARSER: ImageParser = ImageParser;
static COMPRESSION_PARSER: CompressionParser = CompressionParser;
static ARCHIVE_PARSER: ArchiveParser = ArchiveParser;
static DOCUMENT_PARSER: DocumentParser = DocumentParser;
static WORKBOOK_PARSER: WorkbookParser = WorkbookParser;
static BINARY_PARSER: BinaryParser = BinaryParser;

/// The engine's parser registry: one static entry per format parser, consulted
/// by `compare_bytes_internal` for every comparison. Using a static slice avoids
/// even the one-time heap allocation of a lazily built `Vec`; only the parser
/// selected for the detected kind is invoked, so unrelated format modules stay
/// dormant for the whole run.
fn parser_registry() -> &'static [&'static dyn FormatParser] {
    const PARSERS: [&dyn FormatParser; 14] = [
        &TEXT_PARSER,
        &STRUCTURED_PARSER,
        &NOTEBOOK_PARSER,
        &SQLITE_PARSER,
        &EXECUTABLE_PARSER,
        &DEX_PARSER,
        &FONT_PARSER,
        &TABLE_PARSER,
        &IMAGE_PARSER,
        &COMPRESSION_PARSER,
        &ARCHIVE_PARSER,
        &DOCUMENT_PARSER,
        &WORKBOOK_PARSER,
        &BINARY_PARSER,
    ];
    &PARSERS
}

fn parser_for(kind: FileKind) -> Option<&'static dyn FormatParser> {
    parser_registry()
        .iter()
        .copied()
        .find(|parser| parser.kinds().contains(&kind))
}

#[derive(Default)]
struct WalkedFiles {
    files: BTreeMap<String, PathBuf>,
    /// All non-root directories (after exclusions); the value is `true` when
    /// the directory has no entries beneath it. Empty directories still count
    /// as a difference when one side has the directory and the other does not.
    dirs: BTreeMap<String, bool>,
    /// Directories at the depth limit whose contents were not scanned.
    unscanned: Vec<String>,
    /// True when the walk stopped at the directory entry limit before the
    /// tree was fully enumerated.
    scan_truncated: bool,
}

#[derive(Debug, Clone, Copy)]
enum DirExtra {
    LeftEmpty,
    RightEmpty,
    EmptyMismatch,
}

#[derive(Default)]
struct Ctx {
    summary: Summary,
    warnings: Vec<String>,
    excludes: Option<Arc<GlobSet>>,
    /// Shared across every worker of one comparison.
    budget: Arc<ResourceBudget>,
    /// Entries, levels or streams that a limit omitted. Readers bump this when
    /// they skip something, so the enclosing container can be marked
    /// incomplete.
    omitted: usize,
}

impl Ctx {
    fn warn(&mut self, message: String) {
        if self.warnings.len() < 50 {
            self.warnings.push(message);
        } else if self.warnings.len() == 50 {
            self.warnings
                .push("further warnings suppressed".to_string());
        }
    }

    /// A worker context: fresh counters, shared exclusion matcher and budget.
    fn child(excludes: Option<Arc<GlobSet>>, budget: Arc<ResourceBudget>) -> Self {
        Self {
            summary: Summary::default(),
            warnings: Vec::new(),
            excludes,
            budget,
            omitted: 0,
        }
    }

    /// Records that a limit omitted an entry, level or stream.
    fn omit(&mut self) {
        self.omitted += 1;
    }

    fn budget_exhausted(&mut self, label: &str) {
        if self.budget.announce_exhaustion() {
            self.warn(format!(
                "{}: expanded-bytes budget exhausted ({} bytes); remaining unpacked data is skipped",
                display_label(label),
                self.budget.max_expanded_bytes()
            ));
        }
        self.omit();
    }

    /// Charges `bytes` of unpacked data against the shared budget. `false`
    /// means the budget is spent: the warning is emitted once per comparison
    /// and the caller must stop materializing more data.
    fn charge_expanded(&mut self, label: &str, bytes: usize) -> bool {
        if self.budget.charge(bytes as u64) {
            return true;
        }
        self.budget_exhausted(label);
        false
    }

    fn merge(&mut self, other: Self) {
        self.summary.merge(&other.summary);
        self.omitted += other.omitted;
        for warning in other.warnings {
            self.warn(warning);
        }
    }
}

fn fraction(changed: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (changed as f64 / total as f64).clamp(0.0, 1.0)
    }
}

fn average_changed_ratio(changed: u64, left_total: u64, right_total: u64) -> f64 {
    if left_total == 0 && right_total == 0 {
        return 0.0;
    }
    if left_total == 0 || right_total == 0 {
        return 1.0;
    }
    let changed = changed as f64;
    ((changed / left_total as f64 + changed / right_total as f64) / 2.0).clamp(0.0, 1.0)
}

fn body_difference_ratio(body: &DiffBody) -> f64 {
    match body {
        DiffBody::Text(diff) => diff.byte_difference_ratio.clamp(0.0, 1.0),
        DiffBody::Binary(diff) => {
            average_changed_ratio(diff.differing_bytes, diff.left_len, diff.right_len)
        }
        DiffBody::Image(diff) => diff.diff_ratio.clamp(0.0, 1.0),
        DiffBody::Table(diff) => fraction(
            diff.rows.len() as u64,
            diff.left_rows.max(diff.right_rows) as u64,
        ),
        DiffBody::Workbook(diff) => {
            let left_cells: u64 = diff
                .sheets
                .iter()
                .map(|sheet| u64::from(sheet.left_rows) * u64::from(sheet.left_columns))
                .sum();
            let right_cells: u64 = diff
                .sheets
                .iter()
                .map(|sheet| u64::from(sheet.right_rows) * u64::from(sheet.right_columns))
                .sum();
            let changed: u64 = diff
                .sheets
                .iter()
                .map(|sheet| sheet.cells.len() as u64)
                .sum();
            fraction(changed, left_cells.max(right_cells))
        }
        DiffBody::Notebook(diff) => fraction(
            (diff.cells_added + diff.cells_removed + diff.changed_cells.len()) as u64,
            diff.left_cells.max(diff.right_cells) as u64,
        ),
        DiffBody::Audio(diff) => diff.waveform.as_ref().map_or(0.0, |waveform| {
            fraction(
                waveform.changed_windows as u64,
                waveform.left.len().max(waveform.right.len()) as u64,
            )
        }),
        DiffBody::Structured(diff) => diff.difference_ratio.unwrap_or(0.0),
        DiffBody::OneSided(_) => 1.0,
        _ => 0.0,
    }
}

#[cfg(test)]
fn is_completely_different(root: &DiffNode) -> bool {
    root_difference_ratio(root).is_some_and(|ratio| ratio > COMPLETELY_DIFFERENT_THRESHOLD)
}

fn root_difference_ratio(root: &DiffNode) -> Option<f64> {
    if root.status == DiffStatus::Equal {
        return Some(0.0);
    }
    match &root.body {
        DiffBody::Directory(diff) => container_difference_ratio(&diff.entries, diff.total_entries),
        DiffBody::Archive(diff) => container_difference_ratio(&diff.entries, diff.total_entries),
        body => measurable_body_ratio(body),
    }
}

/// A container is not "completely different" merely because every entry has
/// some change. Weight each entry by how much of its content changed, using the
/// same ratios as leaf reports. Entries that are only present on one side count
/// as fully changed. Recursing into nested containers keeps the verdict honest
/// for archives inside archives. If a changed entry has no measurable ratio,
/// the container ratio is unknown rather than being reported as zero.
fn container_difference_ratio(entries: &[DiffNode], total_entries: usize) -> Option<f64> {
    let total = total_entries.max(entries.len());
    if total == 0 {
        return Some(0.0);
    }
    let mut changed = 0.0;
    for entry in entries {
        changed += node_difference_ratio(entry)?;
    }
    Some((changed / total as f64).clamp(0.0, 1.0))
}

fn node_difference_ratio(node: &DiffNode) -> Option<f64> {
    if node.status == DiffStatus::Equal {
        return Some(0.0);
    }
    match &node.body {
        DiffBody::Equal(_) => Some(0.0),
        DiffBody::Directory(diff) => container_difference_ratio(&diff.entries, diff.total_entries),
        DiffBody::Archive(diff) => container_difference_ratio(&diff.entries, diff.total_entries),
        body => measurable_body_ratio(body),
    }
}

/// Semantic bodies without a meaningful total (structured documents, syntax
/// trees, tokens) return `None`. They can still be reported as different, but
/// they never trigger a "completely different" claim or fabricate a percentage.
fn measurable_body_ratio(body: &DiffBody) -> Option<f64> {
    match body {
        DiffBody::Text(_)
        | DiffBody::Binary(_)
        | DiffBody::Image(_)
        | DiffBody::Table(_)
        | DiffBody::Workbook(_)
        | DiffBody::Notebook(_)
        | DiffBody::Audio(_)
        | DiffBody::OneSided(_)
        | DiffBody::Equal(_) => Some(body_difference_ratio(body)),
        DiffBody::Structured(diff) => diff.difference_ratio,
        _ => None,
    }
}

struct EntryComparison {
    entries: Vec<DiffNode>,
    total_entries: usize,
    truncated: bool,
}

/// Match an exclude glob against the full key and each ancestor directory, so
/// `--exclude target` removes `target/...` as users expect.
fn is_excluded(excludes: &GlobSet, key: &str) -> bool {
    if excludes.is_match(key) {
        return true;
    }
    let mut prefix = String::new();
    for part in key.split('/') {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        if excludes.is_match(&prefix) {
            return true;
        }
    }
    false
}

fn merged_key_refs<'a, T, U>(
    left: &'a BTreeMap<String, T>,
    right: &'a BTreeMap<String, U>,
) -> Vec<&'a str> {
    let mut merged = Vec::with_capacity(left.len().saturating_add(right.len()));
    let mut left_keys = left.keys().map(String::as_str).peekable();
    let mut right_keys = right.keys().map(String::as_str).peekable();
    loop {
        match (left_keys.peek(), right_keys.peek()) {
            (Some(left_key), Some(right_key)) => match left_key.cmp(right_key) {
                std::cmp::Ordering::Less => {
                    merged.push(*left_key);
                    left_keys.next();
                }
                std::cmp::Ordering::Greater => {
                    merged.push(*right_key);
                    right_keys.next();
                }
                std::cmp::Ordering::Equal => {
                    merged.push(*left_key);
                    left_keys.next();
                    right_keys.next();
                }
            },
            (Some(left_key), None) => {
                merged.push(*left_key);
                left_keys.next();
            }
            (None, Some(right_key)) => {
                merged.push(*right_key);
                right_keys.next();
            }
            (None, None) => break,
        }
    }
    merged
}

fn entries_status(entries: &[DiffNode]) -> DiffStatus {
    // An unsupported node caused by a depth limit is indeterminate, not a
    // proven difference. Completeness still marks the report truncated, so
    // the CLI exits 3 rather than claiming equality.
    if entries.iter().any(|entry| {
        entry.status.is_different()
            && !(entry.status == DiffStatus::Unsupported
                && entry.completeness == ComparisonCompleteness::Truncated)
    }) {
        DiffStatus::Different
    } else {
        DiffStatus::Equal
    }
}

/// Depth semantics shared by every recursive path. `depth` is the number of
/// container levels between the input root (0) and the current node; unpacking
/// a compressed stream or an archive entry counts as one level, exactly like a
/// directory.
///
/// Leaves (files, archive entries) are compared while `depth <= limit`.
/// Containers (directories, archives, compressed streams) may only expand
/// while `depth < limit`, so their children always land at `depth + 1 <= limit`
/// and a container at the limit reports a single unsupported node instead of
/// enumerating children that could only be rejected.
fn can_expand(depth: usize, limit: usize) -> bool {
    depth < limit
}

fn depth_limit_node(label: &str, note: &str) -> DiffNode {
    DiffNode::new(
        label,
        DiffStatus::Unsupported,
        DiffBody::Unsupported(UnsupportedInfo {
            note: note.to_string(),
        }),
    )
    .with_completeness(ComparisonCompleteness::Truncated)
}

/// Marks a container node incomplete when a limit truncated it.
fn extract_document_text(kind: FileKind, bytes: &[u8]) -> std::result::Result<String, String> {
    match kind {
        FileKind::Pdf => documents::extract_pdf_text(bytes),
        FileKind::Ofd => documents::extract_ofd_text(bytes),
        FileKind::Docx => documents::extract_docx_text(bytes),
        FileKind::Pptx => documents::extract_pptx_text(bytes),
        FileKind::Odt => crate::diff::documents_extra::extract_odt_text(bytes),
        FileKind::Odp => crate::diff::documents_extra::extract_odp_text(bytes),
        FileKind::Epub => crate::diff::documents_extra::extract_epub_text(bytes),
        other => Err(format!("no document text extractor for {}", other.label())),
    }
}

fn document_status(diff: &DocumentDiff) -> DiffStatus {
    let table_changed = diff.tables.iter().any(|table| {
        !table.table.rows.is_empty()
            || !table.table.columns_added.is_empty()
            || !table.table.columns_removed.is_empty()
    });
    if diff.metadata.is_empty() && diff.blocks.is_empty() && !table_changed && diff.media.is_empty()
    {
        DiffStatus::Equal
    } else {
        DiffStatus::Different
    }
}

fn budget_error_node(label: &str, error: &str, ctx: &mut Ctx) -> Option<DiffNode> {
    if !error.contains("expanded-bytes budget exhausted") {
        return None;
    }
    ctx.warn(format!(
        "{}: {error}; remaining document parts were not compared",
        display_label(label)
    ));
    ctx.omit();
    Some(
        DiffNode::new(
            label,
            DiffStatus::Unsupported,
            DiffBody::Unsupported(UnsupportedInfo {
                note: error.to_string(),
            }),
        )
        .with_completeness(ComparisonCompleteness::Truncated),
    )
}

fn complete_unless(node: DiffNode, truncated: bool) -> DiffNode {
    if truncated {
        node.with_completeness(ComparisonCompleteness::Truncated)
    } else {
        node
    }
}

/// Marks input-skipped truncation (which affects the verdict and exit code 3)
/// separately from detail-only truncation (all input compared, detail capped).
fn mark_truncation(node: DiffNode, input_truncated: bool, detail_truncated: bool) -> DiffNode {
    if input_truncated {
        node.with_completeness(ComparisonCompleteness::Truncated)
    } else if detail_truncated {
        node.with_completeness(ComparisonCompleteness::DetailTruncated)
    } else {
        node
    }
}

/// Reads at most `limit + 1` bytes from `reader` so the caller can tell a
/// within-limit payload from one that exceeds it. `limit` is either the
/// configured per-file limit or `UNLIMITED_FILE_BYTES`, which leaves room for
/// the extra byte.
fn read_bounded<R: std::io::Read>(
    reader: R,
    limit: u64,
    into: &mut Vec<u8>,
) -> std::io::Result<usize> {
    reader.take(limit.saturating_add(1)).read_to_end(into)
}

fn read_up_to(file: &mut fs::File, buffer: &mut [u8]) -> Result<usize> {
    let mut total = 0usize;
    while total < buffer.len() {
        match file.read(&mut buffer[total..]) {
            Ok(0) => break,
            Ok(read) => total += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(total)
}

/// Bounded file read: even if the file grows after its metadata was checked,
/// at most `limit + 1` bytes are materialized (TOCTOU).
fn read_file_bounded_hint(path: &Path, limit: u64, known_size: Option<u64>) -> Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    let cap = limit.saturating_add(1);
    let hint = known_size
        .or_else(|| file.metadata().ok().map(|metadata| metadata.len()))
        .map(|length| length.min(cap))
        .unwrap_or(0);
    let mut bytes = Vec::with_capacity(usize::try_from(hint).unwrap_or(0));
    let mut limited = (&mut file).take(cap);
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = limited.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    Ok(bytes)
}

fn read_file_bounded_with_progress(
    path: &Path,
    limit: u64,
    progress: &ProgressHandle,
    base: u64,
    total: u64,
) -> Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    let cap = limit.saturating_add(1);
    let hint = file
        .metadata()
        .map(|metadata| metadata.len().min(cap))
        .unwrap_or(0);
    let mut bytes = Vec::with_capacity(usize::try_from(hint).unwrap_or(0));
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let remaining = cap.saturating_sub(bytes.len() as u64);
        if remaining == 0 {
            break;
        }
        let take = (buffer.len() as u64).min(remaining) as usize;
        let read = file.read(&mut buffer[..take])?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..read]);
        progress.set_file_bytes(base.saturating_add(bytes.len() as u64).min(total));
    }
    Ok(bytes)
}

/// Pre-allocation for a size declared inside an untrusted file. The declaration
/// has already been checked against the per-file limit, but under
/// `--no-file-size-limit` that check is vacuous, so cap the reservation as well.
const MAX_DECLARED_RESERVE: u64 = 16 * 1024 * 1024;

fn reserve_for_declared(declared: u64) -> usize {
    declared.min(MAX_DECLARED_RESERVE) as usize
}

/// Upper bound on the expanded bytes a 7z archive can charge when its entries
/// are decoded. Only entries within `max_file_bytes` reserve budget, so
/// skipped entries do not inflate the estimate; saturating arithmetic keeps
/// malicious declared sizes bounded.
fn seven_zip_declared_total(bytes: &[u8], max_file_bytes: u64) -> Result<u64> {
    let reader = sevenz_rust::SevenZReader::new(
        std::io::Cursor::new(bytes),
        bytes.len() as u64,
        sevenz_rust::Password::empty(),
    )
    .map_err(|error| DiffError::Invalid(format!("7z: {error}")))?;
    let mut total = 0u64;
    for entry in &reader.archive().files {
        if entry.is_directory() {
            continue;
        }
        let size = entry.size();
        if size <= max_file_bytes {
            total = total.saturating_add(size);
        }
    }
    Ok(total)
}

fn xar_parse_u64_field(text: &str, label: &str) -> Result<u64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(DiffError::Invalid(format!("xar toc: empty {label} field")));
    }
    trimmed
        .parse::<u64>()
        .map_err(|_| DiffError::Invalid(format!("xar toc: invalid {label} field {trimmed:?}")))
}

fn xar_decode_hex(text: &str) -> std::result::Result<Vec<u8>, String> {
    let mut digits = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii_whitespace() {
            continue;
        }
        if !ch.is_ascii_hexdigit() {
            return Err(format!("invalid hex digit {ch:?}"));
        }
        digits.push(ch);
    }
    if !digits.len().is_multiple_of(2) {
        return Err("odd number of hex digits".to_string());
    }
    let mut bytes = Vec::with_capacity(digits.len() / 2);
    let mut chars = digits.chars();
    while let (Some(high), Some(low)) = (chars.next(), chars.next()) {
        let high = high
            .to_digit(16)
            .ok_or_else(|| "invalid hex digit".to_string())?;
        let low = low
            .to_digit(16)
            .ok_or_else(|| "invalid hex digit".to_string())?;
        bytes.push(((high << 4) | low) as u8);
    }
    Ok(bytes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum XarDigest {
    Sha1,
    Md5,
    Sha256,
    Sha512,
}

impl XarDigest {
    fn from_header(value: u32) -> Result<Option<Self>> {
        match value {
            0 => Ok(None),
            1 => Ok(Some(Self::Sha1)),
            2 => Ok(Some(Self::Md5)),
            3 => Ok(Some(Self::Sha256)),
            4 => Ok(Some(Self::Sha512)),
            other => Err(DiffError::Invalid(format!(
                "xar: unsupported checksum algorithm {other}"
            ))),
        }
    }

    fn from_style(style: &str) -> Result<Option<Self>> {
        let normalized = style.trim().to_ascii_lowercase().replace('-', "");
        match normalized.as_str() {
            "" | "none" => Ok(None),
            "sha1" => Ok(Some(Self::Sha1)),
            "md5" => Ok(Some(Self::Md5)),
            "sha256" => Ok(Some(Self::Sha256)),
            "sha512" => Ok(Some(Self::Sha512)),
            _ => Err(DiffError::Invalid(format!(
                "xar: unsupported checksum style {style:?}"
            ))),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Sha1 => "sha1",
            Self::Md5 => "md5",
            Self::Sha256 => "sha256",
            Self::Sha512 => "sha512",
        }
    }

    fn len(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Md5 => 16,
            Self::Sha256 => 32,
            Self::Sha512 => 64,
        }
    }

    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha1 => crate::diff::git_index::sha1_digest(data).to_vec(),
            Self::Md5 => md5_digest(data).to_vec(),
            Self::Sha256 => Sha256::digest(data).to_vec(),
            Self::Sha512 => Sha512::digest(data).to_vec(),
        }
    }
}

fn xar_verify_checksum(
    checksum: &(String, String),
    data: &[u8],
    path: &str,
    kind: &str,
) -> Result<()> {
    let Some(digest) = XarDigest::from_style(&checksum.0)? else {
        return Ok(());
    };
    let expected = xar_decode_hex(&checksum.1)
        .map_err(|error| DiffError::Invalid(format!("xar {path}: {kind} checksum: {error}")))?;
    if expected.len() != digest.len() {
        return Err(DiffError::Invalid(format!(
            "xar {path}: {kind} checksum has wrong length ({} != {})",
            expected.len(),
            digest.len()
        )));
    }
    if digest.digest(data) != expected {
        return Err(DiffError::Invalid(format!(
            "xar {path}: {kind} checksum mismatch"
        )));
    }
    Ok(())
}

fn md5_digest(data: &[u8]) -> [u8; 16] {
    const SHIFTS: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const TABLE: [u32; 64] = [
        0xd76a_a478,
        0xe8c7_b756,
        0x2420_70db,
        0xc1bd_ceee,
        0xf57c_0faf,
        0x4787_c62a,
        0xa830_4613,
        0xfd46_9501,
        0x6980_98d8,
        0x8b44_f7af,
        0xffff_5bb1,
        0x895c_d7be,
        0x6b90_1122,
        0xfd98_7193,
        0xa679_438e,
        0x49b4_0821,
        0xf61e_2562,
        0xc040_b340,
        0x265e_5a51,
        0xe9b6_c7aa,
        0xd62f_105d,
        0x0244_1453,
        0xd8a1_e681,
        0xe7d3_fbc8,
        0x21e1_cde6,
        0xc337_07d6,
        0xf4d5_0d87,
        0x455a_14ed,
        0xa9e3_e905,
        0xfcef_a3f8,
        0x676f_02d9,
        0x8d2a_4c8a,
        0xfffa_3942,
        0x8771_f681,
        0x6d9d_6122,
        0xfde5_380c,
        0xa4be_ea44,
        0x4bde_cfa9,
        0xf6bb_4b60,
        0xbebf_bc70,
        0x289b_7ec6,
        0xeaa1_27fa,
        0xd4ef_3085,
        0x0488_1d05,
        0xd9d4_d039,
        0xe6db_99e5,
        0x1fa2_7cf8,
        0xc4ac_5665,
        0xf429_2244,
        0x432a_ff97,
        0xab94_23a7,
        0xfc93_a039,
        0x655b_59c3,
        0x8f0c_cc92,
        0xffef_f47d,
        0x8584_5dd1,
        0x6fa8_7e4f,
        0xfe2c_e6e0,
        0xa301_4314,
        0x4e08_11a1,
        0xf753_7e82,
        0xbd3a_f235,
        0x2ad7_d2bb,
        0xeb86_d391,
    ];
    fn compress(state: &mut [u32; 4], chunk: &[u8; 64]) {
        let mut words = [0u32; 16];
        let (word_chunks, _) = chunk.as_chunks::<4>();
        for (slot, bytes) in words.iter_mut().zip(word_chunks.iter()) {
            *slot = u32::from_le_bytes(*bytes);
        }
        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        for index in 0..64 {
            let (f, g) = match index {
                0..=15 => ((b & c) | ((!b) & d), index),
                16..=31 => ((d & b) | ((!d) & c), (5 * index + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * index + 5) % 16),
                _ => (c ^ (b | !d), (7 * index) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let value = a
                .wrapping_add(f)
                .wrapping_add(TABLE[index])
                .wrapping_add(words[g]);
            b = b.wrapping_add(value.rotate_left(SHIFTS[index]));
            a = temp;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
    }

    let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    let (chunks, remainder) = data.as_chunks::<64>();
    for chunk in chunks {
        compress(&mut state, chunk);
    }
    let mut tail = [0u8; 128];
    tail[..remainder.len()].copy_from_slice(remainder);
    tail[remainder.len()] = 0x80;
    let tail_len = if remainder.len() < 56 { 64 } else { 128 };
    let bit_len = (data.len() as u64).wrapping_mul(8);
    tail[tail_len - 8..tail_len].copy_from_slice(&bit_len.to_le_bytes());
    let (tail_chunks, _) = tail[..tail_len].as_chunks::<64>();
    for chunk in tail_chunks {
        compress(&mut state, chunk);
    }
    let mut digest = [0u8; 16];
    for (index, word) in state.iter().enumerate() {
        digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    digest
}

fn decode_zip_lzma(
    compressed: &[u8],
    size: u64,
    limit: u64,
) -> std::result::Result<Vec<u8>, String> {
    if compressed.len() < 9 {
        return Err("truncated LZMA header".to_string());
    }
    let properties_size = u16::from_le_bytes([compressed[2], compressed[3]]) as usize;
    if properties_size != 5 || compressed.len() < 4 + properties_size {
        return Err(format!(
            "unsupported LZMA properties size {properties_size}"
        ));
    }
    // ZIP method 14 stores 2 version bytes, 2 property-size bytes, the 5
    // LZMA-Alone properties, and then the raw stream. Rebuild a standard
    // .lzma header so the pure-Rust decoder can read it.
    let mut stream = Vec::with_capacity(13 + compressed.len() - 4 - properties_size);
    stream.extend_from_slice(&compressed[4..9]);
    stream.extend_from_slice(&size.to_le_bytes());
    stream.extend_from_slice(&compressed[9..]);
    let mut output = LimitedBuffer::new(limit);
    lzma_rs::lzma_decompress(&mut std::io::Cursor::new(stream), &mut output)
        .map_err(|error| error.to_string())?;
    Ok(output.data)
}

struct LimitedBuffer {
    data: Vec<u8>,
    limit: u64,
}

impl LimitedBuffer {
    fn new(limit: u64) -> Self {
        Self {
            data: Vec::new(),
            limit,
        }
    }
}

impl Write for LimitedBuffer {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let next = (self.data.len() as u64).checked_add(buffer.len() as u64);
        if next.is_none_or(|next| next > self.limit) {
            return Err(std::io::Error::other(
                "zip LZMA output exceeds the detailed-diff limit",
            ));
        }
        self.data.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Adds one to a configured read limit without overflowing when the caller
/// disables the limit with a value near `u64::MAX`.
fn limit_plus_one(limit: u64) -> u64 {
    limit.saturating_add(1)
}

/// Inserts an archive member, keeping the last occurrence for compatibility
/// but warning and marking the comparison incomplete so an overwritten
/// duplicate can never be silently lost.
fn insert_archive_entry<T>(
    entries: &mut BTreeMap<String, T>,
    name: String,
    value: T,
    label: &str,
    ctx: &mut Ctx,
) {
    if entries.contains_key(&name) {
        ctx.warn(format!(
            "{}: duplicate archive entry name {name}; keeping the last one (archive marked incomplete)",
            display_label(label)
        ));
        ctx.omit();
        entries.insert(name.clone(), value);
    } else {
        entries.insert(name, value);
    }
}

/// Normalises an archive member path for comparison: backslashes become
/// slashes and leading root/current-directory prefixes are removed so archives
/// created with `./name`, `/name`, or `.\name` match `name` consistently
/// across readers.
fn normalize_archive_path(raw: &str) -> String {
    let mut path = if raw.contains('\\') {
        raw.replace('\\', "/")
    } else {
        raw.to_owned()
    };
    let mut trim = 0usize;
    loop {
        let rest = &path[trim..];
        if rest.starts_with("./") {
            trim += 2;
        } else if rest.starts_with('/') {
            trim += 1;
        } else {
            break;
        }
    }
    if trim > 0 {
        path.drain(..trim);
    }
    path
}

fn cpio_field(header: &[u8], start: usize) -> Result<usize> {
    let text = std::str::from_utf8(&header[start..start + 8])
        .map_err(|_| DiffError::Invalid("cpio: invalid header field".into()))?;
    usize::from_str_radix(text, 16)
        .map_err(|_| DiffError::Invalid("cpio: invalid header field".into()))
}

fn hash_file_with_gate(gate: &InflightGate, path: &Path) -> Option<String> {
    let size = fs::metadata(path).ok()?.len();
    let _permit = gate.acquire(size);
    file_sha256(path)
}

fn file_sha256(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Some(hex_bytes(&hasher.finalize()))
}

fn finish_hash_hex(hasher: Sha256, algorithm: HashAlgorithm) -> String {
    let digest = hasher.finalize();
    hex_bytes(&digest[..algorithm.digest_bytes()])
}

fn update_sha256_from_file(path: &Path, hasher: &mut Sha256) -> Result<u64> {
    let mut file = fs::File::open(path)?;
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total = total
            .checked_add(read as u64)
            .ok_or_else(|| DiffError::Invalid("hash input size overflow".to_string()))?;
    }
    Ok(total)
}

fn hash_artifact_path(
    path: &Path,
    algorithm: HashAlgorithm,
    excludes: Option<&GlobSet>,
) -> Result<(String, u64, FileKind)> {
    let metadata = fs::metadata(path)?;
    if metadata.is_file() {
        let mut hasher = Sha256::new();
        let size = update_sha256_from_file(path, &mut hasher)?;
        return Ok((finish_hash_hex(hasher, algorithm), size, FileKind::Binary));
    }
    if metadata.is_dir() {
        let mut hasher = Sha256::new();
        hasher.update(b"diff-everything-directory-sha256-v1\0");
        let mut total = 0u64;
        let mut count = 0u64;
        for entry in walkdir::WalkDir::new(path)
            .follow_links(false)
            .sort_by_file_name()
        {
            let entry = entry.map_err(|error| {
                DiffError::Invalid(format!("cannot hash directory {}: {error}", path.display()))
            })?;
            if !entry.file_type().is_file() {
                continue;
            }
            let relative = entry.path().strip_prefix(path).map_err(|error| {
                DiffError::Invalid(format!("cannot hash directory {}: {error}", path.display()))
            })?;
            let key = crate::sync::relative_key(relative)?;
            if excludes.is_some_and(|excludes| is_excluded(excludes, &key)) {
                continue;
            }
            let mut file_hasher = Sha256::new();
            let file_size = update_sha256_from_file(entry.path(), &mut file_hasher)?;
            let digest = file_hasher.finalize();
            hasher.update(b"F\0");
            hasher.update((key.len() as u64).to_le_bytes());
            hasher.update(key.as_bytes());
            hasher.update(digest);
            total = total
                .checked_add(file_size)
                .ok_or_else(|| DiffError::Invalid("hash input size overflow".to_string()))?;
            count = count
                .checked_add(1)
                .ok_or_else(|| DiffError::Invalid("hash file count overflow".to_string()))?;
        }
        hasher.update(b"E\0");
        hasher.update(count.to_le_bytes());
        return Ok((
            finish_hash_hex(hasher, algorithm),
            total,
            FileKind::Directory,
        ));
    }
    Err(DiffError::Invalid(format!(
        "SHA comparison supports regular files and directories only: {}",
        path.display()
    )))
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn detect_directory_renames(
    gate: &InflightGate,
    left_only: &[String],
    right_only: &[String],
    left_files: &BTreeMap<String, PathBuf>,
    right_files: &BTreeMap<String, PathBuf>,
) -> BTreeMap<String, String> {
    if left_only.is_empty() || right_only.is_empty() {
        return BTreeMap::new();
    }
    let mut right_by_size: BTreeMap<u64, Vec<&String>> = BTreeMap::new();
    for key in right_only {
        if let Ok(metadata) = fs::metadata(&right_files[key]) {
            right_by_size.entry(metadata.len()).or_default().push(key);
        }
    }
    let mut right_hashes: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut used_right = BTreeSet::new();
    let mut pairs = BTreeMap::new();
    for left_key in left_only {
        let left_path = &left_files[left_key];
        let Ok(size) = fs::metadata(left_path).map(|metadata| metadata.len()) else {
            continue;
        };
        let Some(candidates) = right_by_size.get(&size) else {
            continue;
        };
        let Some(left_hash) = hash_file_with_gate(gate, left_path) else {
            continue;
        };
        for candidate in candidates {
            if used_right.contains(*candidate) {
                continue;
            }
            let hash = right_hashes
                .entry((*candidate).clone())
                .or_insert_with(|| hash_file_with_gate(gate, &right_files[*candidate]));
            if hash.as_deref() == Some(left_hash.as_str()) {
                used_right.insert((*candidate).clone());
                pairs.insert(left_key.clone(), (*candidate).clone());
                break;
            }
        }
    }
    pairs
}

fn detect_archive_renames(
    left_only: &[String],
    right_only: &[String],
    left_entries: &BTreeMap<String, Vec<u8>>,
    right_entries: &BTreeMap<String, Vec<u8>>,
) -> BTreeMap<String, String> {
    if left_only.is_empty() || right_only.is_empty() {
        return BTreeMap::new();
    }
    let mut pairs = BTreeMap::new();
    let mut used_right = BTreeSet::new();
    for left_key in left_only {
        let left_data = &left_entries[left_key];
        let left_hash = hex_bytes(&Sha256::digest(left_data));
        for candidate in right_only {
            if used_right.contains(candidate) {
                continue;
            }
            let right_data = &right_entries[candidate];
            if right_data.len() == left_data.len()
                && hex_bytes(&Sha256::digest(right_data)) == left_hash
            {
                used_right.insert(candidate.clone());
                pairs.insert(left_key.clone(), candidate.clone());
                break;
            }
        }
    }
    pairs
}

fn effective_kind(left: FileKind, right: FileKind) -> FileKind {
    if left == right {
        return left;
    }
    if left.is_structured() && right.is_structured() {
        return FileKind::Structured;
    }
    if left.is_document() && right.is_document() {
        return FileKind::DocumentCross;
    }
    if left.is_textual() && right.is_textual() {
        return FileKind::Text;
    }
    if left == FileKind::Unknown {
        return right;
    }
    if right == FileKind::Unknown {
        return left;
    }
    FileKind::Binary
}

fn is_arsc_name(name: &str) -> bool {
    name.rsplit(['/', '\\'])
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("resources.arsc"))
}

fn equal_node(label: &str, kind: FileKind, note: &str) -> DiffNode {
    DiffNode::new(
        label,
        DiffStatus::Equal,
        DiffBody::Equal(EqualInfo {
            kind,
            note: note.to_string(),
        }),
    )
}

fn display_label(label: &str) -> &str {
    if label.is_empty() { "<root>" } else { label }
}

/// Decode an image while refusing attacker-declared dimensions that would make
/// the pixel compare loop or region grid allocate excessive memory. Oversized
/// images fall back to the byte comparison instead of exhausting the process.
fn decode_image_bounded(bytes: &[u8]) -> std::result::Result<image::DynamicImage, String> {
    const MAX_IMAGE_SIDE: u32 = 65_535;
    const MAX_IMAGE_PIXELS: u64 = 64_000_000;
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    let (width, height) = reader
        .into_dimensions()
        .map_err(|error| error.to_string())?;
    if width == 0
        || height == 0
        || width > MAX_IMAGE_SIDE
        || height > MAX_IMAGE_SIDE
        || u64::from(width).saturating_mul(u64::from(height)) > MAX_IMAGE_PIXELS
    {
        return Err(format!(
            "image dimensions {width}x{height} exceed the {MAX_IMAGE_PIXELS} pixel safety limit"
        ));
    }
    image::load_from_memory(bytes).map_err(|error| error.to_string())
}

fn warn_type_mismatch(label: &str, left_kind: FileKind, right_kind: FileKind, ctx: &mut Ctx) {
    if left_kind != right_kind && !(left_kind.is_textual() && right_kind.is_textual()) {
        let kind = effective_kind(left_kind, right_kind);
        ctx.warn(format!(
            "{}: type mismatch ({} vs {}), comparing as {}",
            display_label(label),
            left_kind.label(),
            right_kind.label(),
            kind.label()
        ));
    }
}

fn record_file_result(node: &DiffNode, ctx: &mut Ctx) {
    ctx.summary.files_compared += 1;
    if node.status == DiffStatus::Equal {
        ctx.summary.files_equal += 1;
    } else {
        ctx.summary.files_changed += 1;
    }
}

fn audio_tags(file: &lofty::file::TaggedFile) -> BTreeMap<String, String> {
    use lofty::file::TaggedFileExt;
    let mut tags = BTreeMap::new();
    for tag in file.tags() {
        for item in tag.items() {
            let key = format!("{:?}", item.key());
            let value = item
                .value()
                .text()
                .or_else(|| item.value().locator())
                .unwrap_or("<binary>")
                .to_string();
            tags.insert(key, value);
        }
    }
    tags
}

fn add_executable_byte_changes(
    diff: &mut StructuredDiff,
    left_value: &serde_json::Value,
    right_value: &serde_json::Value,
    left_bytes: &[u8],
    right_bytes: &[u8],
    max_changes: usize,
) {
    let left_sections = executable_sections(left_value);
    let right_sections = executable_sections(right_value);
    for (name, left_section) in left_sections {
        let Some(right_section) = right_sections.get(&name) else {
            continue;
        };
        let left_offset = left_section["offset"].as_u64().unwrap_or(0) as usize;
        let right_offset = right_section["offset"].as_u64().unwrap_or(0) as usize;
        let left_size = left_section["file_size"].as_u64().unwrap_or(0) as usize;
        let right_size = right_section["file_size"].as_u64().unwrap_or(0) as usize;
        if left_size == 0 && right_size == 0 {
            continue;
        }
        let Some(left_data) = left_bytes.get(left_offset..left_offset.saturating_add(left_size))
        else {
            continue;
        };
        let Some(right_data) =
            right_bytes.get(right_offset..right_offset.saturating_add(right_size))
        else {
            continue;
        };
        if left_data == right_data {
            continue;
        }
        let common = left_data.len().min(right_data.len());
        let first = (0..common)
            .find(|index| left_data[*index] != right_data[*index])
            .unwrap_or(common);
        let differing = left_data
            .iter()
            .zip(right_data.iter())
            .filter(|(left, right)| left != right)
            .count()
            + left_data.len().abs_diff(right_data.len());
        let left_absolute = left_offset as u64 + first as u64;
        let right_absolute = right_offset as u64 + first as u64;
        let change = StructuredChange {
            path: format!("$.sections[{name}].byte_diff"),
            kind: StructuredChangeKind::Changed,
            left: Some(serde_json::json!({
                "file_offset": left_offset,
                "absolute_offset": left_absolute,
                "relative_offset": first,
                "differing_bytes": differing,
                "size": left_data.len(),
                "hex": hex_excerpt(left_data, first),
            })),
            right: Some(serde_json::json!({
                "file_offset": right_offset,
                "absolute_offset": right_absolute,
                "relative_offset": first,
                "differing_bytes": differing,
                "size": right_data.len(),
                "hex": hex_excerpt(right_data, first),
            })),
            breaking: false,
        };
        if diff.changes.len() >= max_changes {
            diff.truncated = true;
            break;
        }
        diff.changes.push(change);
    }
}

fn executable_sections(value: &serde_json::Value) -> BTreeMap<String, &serde_json::Value> {
    let mut sections = BTreeMap::new();
    if let Some(items) = value.get("sections").and_then(|value| value.as_array()) {
        for section in items {
            if let Some(name) = section.get("name").and_then(|value| value.as_str()) {
                sections.entry(name.to_string()).or_insert(section);
            }
        }
    }
    sections
}

fn hex_excerpt(data: &[u8], first: usize) -> String {
    let start = first.saturating_sub(8);
    let end = first.saturating_add(24).min(data.len());
    if start >= end {
        return String::new();
    }
    data[start..end]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn attach_image_metadata(diff: &mut ImageDiff, left: &[u8], right: &[u8]) {
    let (Ok(left_meta), Ok(right_meta)) = (
        crate::diff::image_meta::inspect_image(left),
        crate::diff::image_meta::inspect_image(right),
    ) else {
        return;
    };
    let (Some(left_map), Some(right_map)) = (left_meta.as_object(), right_meta.as_object()) else {
        return;
    };
    append_image_metadata_changes(diff, left_map, right_map);
}

fn append_image_metadata_changes(
    diff: &mut ImageDiff,
    left_map: &serde_json::Map<String, serde_json::Value>,
    right_map: &serde_json::Map<String, serde_json::Value>,
) {
    let mut keys: BTreeSet<&String> = left_map.keys().chain(right_map.keys()).collect();
    keys.retain(|key| key.as_str() != "width" && key.as_str() != "height");
    for key in keys {
        let left_value = left_map.get(key);
        let right_value = right_map.get(key);
        if left_value == right_value {
            continue;
        }
        diff.metadata.push(FieldChange {
            path: format!("metadata/{key}"),
            left: left_value.map(|value| value.to_string()),
            right: right_value.map(|value| value.to_string()),
        });
    }
}

fn structured_collection_ratio(
    left_kind: FileKind,
    right_kind: FileKind,
    left: &serde_json::Value,
    right: &serde_json::Value,
    diff: &StructuredDiff,
) -> Option<f64> {
    if left_kind != right_kind {
        return None;
    }
    let count = |value: &serde_json::Value| -> Option<usize> {
        match left_kind {
            FileKind::JsonLines => value.as_array().map(Vec::len),
            FileKind::Subtitle => value.get("cues").and_then(|v| v.as_array()).map(Vec::len),
            FileKind::Markdown => value.get("blocks").and_then(|v| v.as_array()).map(Vec::len),
            FileKind::Properties => value.as_object().map(|map| map.len()),
            FileKind::Hcl => {
                value
                    .get("attributes")
                    .and_then(|v| v.as_object())
                    .map(|attributes| {
                        attributes.len()
                            + value
                                .get("blocks")
                                .and_then(|v| v.as_object())
                                .map_or(0, |blocks| {
                                    blocks
                                        .values()
                                        .map(|v| v.as_array().map_or(0, Vec::len))
                                        .sum()
                                })
                    })
            }
            FileKind::Lmdb | FileKind::BerkeleyDb | FileKind::RocksDbSstable => value
                .get("logical")
                .and_then(|v| v.get("entries"))
                .and_then(serde_json::Value::as_array)
                .map(Vec::len),
            FileKind::RedisRdb => value
                .get("databases")
                .and_then(serde_json::Value::as_object)
                .map(|databases| {
                    databases
                        .values()
                        .filter_map(|db| {
                            db.get("keys")
                                .and_then(serde_json::Value::as_array)
                                .map(Vec::len)
                        })
                        .sum()
                }),
            _ => None,
        }
    };
    let (Some(left_count), Some(right_count)) = (count(left), count(right)) else {
        return None;
    };
    let total = left_count.max(right_count);
    let ratio = if total == 0 {
        if diff.changes.is_empty() { 0.0 } else { 1.0 }
    } else {
        (diff.changes.len() as f64 / total as f64).clamp(0.0, 1.0)
    };
    Some(ratio)
}

fn structured_fallback_is_binary(kind: FileKind, bytes: &[u8]) -> bool {
    match kind {
        FileKind::Bson
        | FileKind::Midi
        | FileKind::Numpy
        | FileKind::Safetensors
        | FileKind::Gguf
        | FileKind::Onnx
        | FileKind::PyTorch
        | FileKind::Tflite
        | FileKind::FlatBuffers
        | FileKind::Glb
        | FileKind::Dicom
        | FileKind::Fits
        | FileKind::Matlab
        | FileKind::Rar
        | FileKind::Fat
        | FileKind::Ntfs
        | FileKind::Hfs
        | FileKind::Udf
        | FileKind::Exfat
        | FileKind::AndroidLp
        | FileKind::Wim
        | FileKind::Vhd
        | FileKind::Vhdx
        | FileKind::Vmdk
        | FileKind::Qcow2
        | FileKind::AndroidSparse
        | FileKind::Erofs
        | FileKind::ArrowIpc
        | FileKind::Hdf5
        | FileKind::DuckDb
        | FileKind::RedisRdb
        | FileKind::Lmdb
        | FileKind::BerkeleyDb
        | FileKind::RocksDbSstable
        | FileKind::Psd
        | FileKind::Ora
        | FileKind::Xps
        | FileKind::Visio
        | FileKind::Exr
        | FileKind::Pyc
        | FileKind::LuaBytecode
        | FileKind::DotNetMetadata
        | FileKind::Msg
        | FileKind::Msi
        | FileKind::LegacyDoc
        | FileKind::LegacyPpt
        | FileKind::Pdb
        | FileKind::Regf
        | FileKind::Lnk
        | FileKind::Evtx => true,
        FileKind::Certificate => !std::str::from_utf8(bytes)
            .is_ok_and(|text| text.contains("-----BEGIN CERTIFICATE-----")),
        _ => false,
    }
}

fn structured_rows_truncated(value: &serde_json::Value) -> bool {
    value
        .get("rows_truncated")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn structured_format(kind: FileKind, hint: &str) -> String {
    let lower = hint.to_ascii_lowercase();
    if kind == FileKind::Properties && (lower == ".env" || lower.ends_with(".env")) {
        return "dotenv".to_string();
    }
    if kind == FileKind::Json {
        if lower.ends_with(".ipynb") {
            return "notebook".to_string();
        }
        if lower.ends_with(".json5") {
            return "json5".to_string();
        }
    }
    structured::format_label(kind).to_string()
}

fn spreadsheet_format(hint: &str) -> &'static str {
    let lower = hint.to_ascii_lowercase();
    if lower.ends_with(".ods") {
        "ods"
    } else if lower.ends_with(".xls") {
        "xls"
    } else {
        "xlsx"
    }
}

struct StreamCompare {
    equal: bool,
    differing_bytes: u64,
    first_difference: Option<u64>,
}

fn compare_streams(left: &Path, right: &Path) -> Result<StreamCompare> {
    let mut left_reader = BufReader::new(fs::File::open(left)?);
    let mut right_reader = BufReader::new(fs::File::open(right)?);
    let mut left_buffer = [0u8; 64 * 1024];
    let mut right_buffer = [0u8; 64 * 1024];

    let mut offset = 0u64;
    let mut differing_bytes = 0u64;
    let mut first_difference = None;

    loop {
        let left_len = read_chunk(&mut left_reader, &mut left_buffer)?;
        let right_len = read_chunk(&mut right_reader, &mut right_buffer)?;
        if left_len == 0 && right_len == 0 {
            break;
        }

        let common = left_len.min(right_len);
        for index in 0..common {
            if left_buffer[index] != right_buffer[index] {
                differing_bytes += 1;
                if first_difference.is_none() {
                    first_difference = Some(offset + index as u64);
                }
            }
        }

        if left_len != right_len {
            let extra = left_len.max(right_len) - common;
            differing_bytes += extra as u64;
            if first_difference.is_none() {
                first_difference = Some(offset + common as u64);
            }
        }

        offset += left_len as u64;
    }

    Ok(StreamCompare {
        equal: differing_bytes == 0,
        differing_bytes,
        first_difference,
    })
}

fn files_byte_identical(left: &Path, right: &Path) -> Result<bool> {
    let mut left_reader = fs::File::open(left)?;
    let mut right_reader = fs::File::open(right)?;
    let mut left_buffer = [0u8; 64 * 1024];
    let mut right_buffer = [0u8; 64 * 1024];
    loop {
        let left_read = read_chunk(&mut left_reader, &mut left_buffer)?;
        let right_read = read_chunk(&mut right_reader, &mut right_buffer)?;
        if left_read != right_read || left_buffer[..left_read] != right_buffer[..right_read] {
            return Ok(false);
        }
        if left_read == 0 {
            return Ok(true);
        }
    }
}

fn read_chunk<R: Read>(reader: &mut R, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buffer.len() {
        match reader.read(&mut buffer[total..])? {
            0 => break,
            read => total += read,
        }
    }
    Ok(total)
}

#[cfg(test)]
#[path = "../tests/unit/engine.rs"]
mod tests;
