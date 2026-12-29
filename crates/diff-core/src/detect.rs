use crate::diff::{
    arrow_ipc, berkeley_db, dicom, duckdb, fits, hdf5, lmdb, mat, openssh_key, redis_rdb, rocksdb,
};
use crate::model::FileKind;
use std::borrow::Cow;
use std::path::Path;

/// Enough leading bytes for every header magic checked in `detect_bytes`,
/// including the ext4 superblock at offset 1080, the Android LP geometry at
/// offsets 4096/8192, metadata at 12288 and the UDF Volume Recognition
/// Sequence starting at sector 16 (32768).
const DETECT_HEADER_BYTES: usize = 64 * 1024;

/// Detect the broad file kind. Container/document extensions are checked
/// before magic bytes (e.g. .docx/.xlsx are ZIP files underneath).
pub fn detect_file(path: &Path) -> FileKind {
    if path.is_dir() {
        return FileKind::Directory;
    }

    let name_os = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_else(|| Cow::Borrowed(""));
    let name = lowercase_cow(&name_os);

    if let Some(kind) = kind_from_name(&name)
        && is_container_extension(kind)
    {
        return kind;
    }

    let kind = match std::fs::File::open(path) {
        Ok(mut file) => {
            let len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
            const INLINE_BYTES: usize = 4096;
            let mut inline = [0u8; INLINE_BYTES];
            let inline_read = read_header(&mut file, &mut inline);
            let header_owned: Vec<u8>;
            let header: &[u8] = if inline_read < INLINE_BYTES {
                &inline[..inline_read]
            } else {
                let capacity = usize::try_from(len.min(DETECT_HEADER_BYTES as u64))
                    .unwrap_or(0)
                    .max(INLINE_BYTES);
                let mut bytes = Vec::with_capacity(capacity);
                bytes.extend_from_slice(&inline[..inline_read]);
                let mut scratch = [0u8; INLINE_BYTES];
                while bytes.len() < DETECT_HEADER_BYTES {
                    let want = (DETECT_HEADER_BYTES - bytes.len()).min(scratch.len());
                    let read = read_header(&mut file, &mut scratch[..want]);
                    if read == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&scratch[..read]);
                }
                header_owned = bytes;
                &header_owned[..]
            };
            let mut tail = [0u8; 8];
            let tail_read =
                if len >= 8 && std::io::Seek::seek(&mut file, std::io::SeekFrom::End(-8)).is_ok() {
                    read_header(&mut file, &mut tail)
                } else {
                    0
                };
            let mut kind = detect_bytes(&name, header);
            if tail_read == 8
                && rocksdb::is_sstable_tail(&tail)
                && !is_protected_content_magic(detect_bytes("", header))
                && matches!(
                    kind,
                    FileKind::Unknown
                        | FileKind::Text
                        | FileKind::Binary
                        | FileKind::Sqlite
                        | FileKind::RocksDbSstable
                )
            {
                kind = FileKind::RocksDbSstable;
            }
            kind
        }
        Err(_) => detect_bytes(&name, &[]),
    };
    if kind != FileKind::Unknown {
        return kind;
    }

    kind_from_name(&name).unwrap_or(kind)
}

fn lowercase_cow(name: &str) -> Cow<'_, str> {
    if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(name)
    }
}

fn is_protected_content_magic(kind: FileKind) -> bool {
    matches!(
        kind,
        FileKind::Sqlite
            | FileKind::BerkeleyDb
            | FileKind::DuckDb
            | FileKind::Lmdb
            | FileKind::RedisRdb
    )
}

fn read_header(file: &mut std::fs::File, buffer: &mut [u8]) -> usize {
    let mut total = 0usize;
    while total < buffer.len() {
        match std::io::Read::read(file, &mut buffer[total..]) {
            Ok(0) => break,
            Ok(read) => total += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    total
}

/// Extension/name hint without reading file contents.
pub(crate) fn extension_kind(name: &str) -> Option<FileKind> {
    let lower = lowercase_cow(name);
    kind_from_name(&lower)
}

/// Detect a file kind from its name and the leading bytes already read by the
/// engine. Uses the same 64 KiB header window as [`detect_file`] so detection is
/// identical without opening the file a second time.
pub(crate) fn detect_header_bytes(name: &str, bytes: &[u8]) -> FileKind {
    let header = &bytes[..bytes.len().min(DETECT_HEADER_BYTES)];
    let mut kind = detect_bytes(name, header);
    if rocksdb::is_sstable_tail(bytes)
        && !is_protected_content_magic(detect_bytes("", header))
        && matches!(
            kind,
            FileKind::Unknown
                | FileKind::Text
                | FileKind::Binary
                | FileKind::Sqlite
                | FileKind::RocksDbSstable
        )
    {
        kind = FileKind::RocksDbSstable;
    }
    kind
}

/// Detect a file kind from a name and its leading bytes.
pub fn detect_bytes(name: &str, bytes: &[u8]) -> FileKind {
    let lower = lowercase_cow(name);

    // Property lists can start with an XML declaration or the binary plist
    // magic, so the extension must win over generic XML detection.
    if lower.ends_with(".plist") {
        return FileKind::Plist;
    }
    // Java class files share 0xcafebabe with fat Mach-O archives. The major
    // version field disambiguates them: Java majors start at 45.
    if lower.ends_with(".class") {
        return FileKind::JavaClass;
    }
    // TensorFlow Lite files are binary FlatBuffers (never ZIP archives);
    // keep the extension authoritative even for truncated/malformed inputs.
    if lower.ends_with(".tflite") {
        return FileKind::Tflite;
    }
    // glTF Binary 2.0 files are binary containers with a `glTF` magic header;
    // keep the extension authoritative even for truncated/malformed inputs.
    if lower.ends_with(".glb") {
        return FileKind::Glb;
    }

    if let Some(kind) = kind_from_name(&lower)
        && is_container_extension(kind)
    {
        return kind;
    }

    if crate::diff::tflite::looks_like_tflite(bytes) {
        return FileKind::Tflite;
    }
    if crate::diff::lnk::is_lnk_header(bytes) {
        return FileKind::Lnk;
    }
    if crate::diff::regf::is_regf_header(bytes) {
        return FileKind::Regf;
    }
    if crate::diff::evtx::is_evtx_header(bytes) {
        return FileKind::Evtx;
    }

    if is_png(bytes)
        || is_jpeg(bytes)
        || is_gif(bytes)
        || is_webp(bytes)
        || is_bmp(bytes)
        || is_tiff(bytes)
    {
        return FileKind::Image;
    }
    if is_wav(bytes) || is_flac(bytes) || is_ogg(bytes) || is_aiff(bytes) || is_id3(bytes) {
        return FileKind::Audio;
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) || bytes.starts_with(&[0x00, 0x00, 0x02, 0x00])
    {
        return FileKind::Ico;
    }
    if bytes.len() >= 6
        && bytes.starts_with(b"8BPS")
        && matches!(u16::from_be_bytes([bytes[4], bytes[5]]), 1 | 2)
    {
        return FileKind::Psd;
    }
    if bytes.starts_with(&[0x76, 0x2f, 0x31, 0x01]) {
        return FileKind::Exr;
    }
    if bytes.starts_with(b"dex\n") {
        return FileKind::Dex;
    }
    if crate::diff::pyc::looks_like_pyc(bytes) {
        return FileKind::Pyc;
    }
    if crate::diff::lua_bytecode::looks_like_lua_bytecode(bytes) {
        return FileKind::LuaBytecode;
    }
    if crate::diff::pdb::looks_like_pdb(bytes) {
        return FileKind::Pdb;
    }
    if bytes.starts_with(b"MThd") {
        return FileKind::Midi;
    }
    if bytes.starts_with(b"GGUF") {
        return FileKind::Gguf;
    }
    if crate::diff::glb::looks_like_glb(bytes) {
        return FileKind::Glb;
    }
    if bytes.starts_with(b"MSWIM\0\0\0") {
        return FileKind::Wim;
    }
    if bytes.starts_with(b"vhdxfile") {
        return FileKind::Vhdx;
    }
    if bytes.starts_with(b"conectix") || (bytes.len() >= 520 && &bytes[512..520] == b"cxsparse") {
        return FileKind::Vhd;
    }
    if bytes.starts_with(b"KDMV")
        || bytes.starts_with(b"COWD")
        || bytes.starts_with(b"# Disk DescriptorFile")
    {
        return FileKind::Vmdk;
    }
    if bytes.starts_with(b"QFI\xfb") {
        return FileKind::Qcow2;
    }
    if bytes.starts_with(&[0x3a, 0xff, 0x26, 0xed]) {
        return FileKind::AndroidSparse;
    }
    if crate::diff::android_lp::is_android_lp_volume(bytes) {
        return FileKind::AndroidLp;
    }
    if bytes.len() >= 1028 && bytes[1024..1028] == [0xe2, 0xe1, 0xf5, 0xe0] {
        return FileKind::Erofs;
    }
    if bytes.starts_with(b"\x93NUMPY") {
        return FileKind::Numpy;
    }
    if bytes.len() >= 132 && bytes.get(128..132) == Some(b"DICM".as_slice()) {
        return FileKind::Dicom;
    }
    if fits::looks_like_fits(bytes) {
        return FileKind::Fits;
    }
    if mat::looks_like_mat_magic(bytes) {
        return FileKind::Matlab;
    }
    if is_snappy_framed(bytes) {
        return FileKind::Snappy;
    }
    if is_pem_certificate(bytes) {
        return FileKind::Certificate;
    }
    if is_git_index(bytes) {
        return FileKind::GitIndex;
    }
    if is_ssh_public_key(bytes) {
        return FileKind::SshPublicKey;
    }
    if bytes.starts_with(&[0x03, 0x00, 0x08, 0x00]) {
        return FileKind::AndroidXml;
    }
    if bytes.len() >= 262 && &bytes[257..262] == b"ustar" {
        return FileKind::Tar;
    }
    if bytes.starts_with(b"\0asm") {
        return FileKind::Wasm;
    }
    if bytes.starts_with(b"%PDF-") {
        return FileKind::Pdf;
    }
    if bytes.starts_with(b"bplist00") {
        return FileKind::Plist;
    }
    if bytes.starts_with(&[0xde, 0x12, 0x04, 0x95]) || bytes.starts_with(&[0x95, 0x04, 0x12, 0xde])
    {
        return FileKind::Mo;
    }
    if bytes.starts_with(b"SQLite format 3\0") {
        return FileKind::Sqlite;
    }
    if bytes.starts_with(&[0xca, 0xfe, 0xba, 0xbe])
        && bytes.len() >= 8
        && u16::from_be_bytes([bytes[6], bytes[7]]) >= 45
    {
        return FileKind::JavaClass;
    }
    if bytes.len() >= 0x40
        && bytes.starts_with(b"MZ")
        && crate::diff::dotnet::looks_like_dotnet_pe(bytes, &lower)
    {
        return FileKind::DotNetMetadata;
    }
    if is_executable(bytes) {
        return FileKind::Executable;
    }
    if is_font(bytes) {
        return FileKind::Font;
    }
    if bytes.starts_with(b"070701") || bytes.starts_with(b"070702") {
        return FileKind::Cpio;
    }
    if bytes.starts_with(&[0xED, 0xAB, 0xEE, 0xDB]) {
        return FileKind::Rpm;
    }
    if bytes.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        return FileKind::Zstd;
    }
    if bytes.len() >= 2 && bytes[0] == 0x80 && (2..=5).contains(&bytes[1]) {
        return FileKind::Pickle;
    }
    if bytes.starts_with(b"MSCF") {
        return FileKind::Cab;
    }
    if bytes.starts_with(b"xar!") {
        return FileKind::Xar;
    }
    if bytes.starts_with(b"!<arch>\n") {
        return FileKind::Ar;
    }
    if is_ora(bytes) {
        return FileKind::Ora;
    }
    if is_xps(bytes) {
        return FileKind::Xps;
    }
    if is_visio(bytes) {
        return FileKind::Visio;
    }
    if crate::diff::cfb::is_cfb(bytes) {
        return detect_cfb_kind(bytes);
    }
    if is_zip(bytes) {
        if crate::diff::pytorch::looks_like_pytorch_zip(bytes) || is_pytorch_extension(&lower) {
            return FileKind::PyTorch;
        }
        return FileKind::Zip;
    }
    if bytes.starts_with(b"7z\xbc\xaf\x27\x1c") {
        return FileKind::SevenZip;
    }
    if bytes.starts_with(b"Rar!\x1a\x07\x00") || bytes.starts_with(b"Rar!\x1a\x07\x01\x00") {
        return FileKind::Rar;
    }
    if bytes.starts_with(b"PAR1") {
        return FileKind::Parquet;
    }
    if bytes.starts_with(b"Obj\x01") {
        return FileKind::Avro;
    }
    if is_orc(bytes) {
        return FileKind::Orc;
    }
    if arrow_ipc::is_arrow_file_header(bytes) || arrow_ipc::is_arrow_stream_header(bytes) {
        return FileKind::ArrowIpc;
    }
    if hdf5::is_hdf5_header(bytes) {
        return FileKind::Hdf5;
    }
    if duckdb::is_duckdb_header(bytes) {
        return FileKind::DuckDb;
    }
    if redis_rdb::is_redis_rdb_header(bytes) {
        return FileKind::RedisRdb;
    }
    if lmdb::is_lmdb_header(bytes) {
        return FileKind::Lmdb;
    }
    if berkeley_db::is_berkeley_db_header(bytes) {
        return FileKind::BerkeleyDb;
    }
    if bytes.starts_with(b"hsqs") || bytes.starts_with(b"sqsh") {
        return FileKind::Squashfs;
    }
    if bytes.starts_with(b"{\\rtf") {
        return FileKind::Rtf;
    }
    if is_avi(bytes) || bytes.starts_with(b"FLV\x01") {
        return FileKind::Video;
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        if is_image_ftyp(bytes) {
            return FileKind::Image;
        }
        if is_audio_ftyp(bytes) {
            return FileKind::Audio;
        }
        return FileKind::Video;
    }
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return FileKind::Video;
    }
    if bytes.len() >= 1082 && bytes[1080..1082] == [0x53, 0xEF] {
        return FileKind::Ext4;
    }
    if crate::diff::exfat::is_exfat_boot(bytes) {
        return FileKind::Exfat;
    }
    if crate::diff::filesystems::is_fat_boot(bytes, &lower) {
        return FileKind::Fat;
    }
    if crate::diff::filesystems::is_ntfs_boot(bytes) {
        return FileKind::Ntfs;
    }
    if crate::diff::filesystems::is_hfs_volume(bytes) {
        return FileKind::Hfs;
    }
    if crate::diff::udf::is_udf_volume(bytes) {
        return FileKind::Udf;
    }
    if bytes.starts_with(&[0x1F, 0x8B]) {
        return FileKind::Gzip;
    }
    if is_bzip2(bytes) {
        return FileKind::Bzip2;
    }
    if bytes.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0]) {
        return FileKind::Xz;
    }
    if bytes.starts_with(&[0x04, 0x22, 0x4D, 0x18]) {
        return FileKind::Lz4;
    }
    if is_xml(bytes) {
        return FileKind::Xml;
    }
    if rocksdb::is_sstable_tail(bytes) {
        return FileKind::RocksDbSstable;
    }

    // Extension fallbacks that require structural validation so arbitrary
    // files with these extensions are not misclassified.
    if (lower.ends_with(".dcm") || lower.ends_with(".dicom")) && dicom::looks_like_dicom(bytes) {
        return FileKind::Dicom;
    }
    if (lower.ends_with(".fits") || lower.ends_with(".fit") || lower.ends_with(".fts"))
        && fits::looks_like_fits_structure(bytes)
    {
        return FileKind::Fits;
    }
    if lower.ends_with(".mat") && mat::looks_like_mat(bytes) {
        return FileKind::Matlab;
    }

    if let Some(kind) = kind_from_name(&lower)
        && kind != FileKind::Unknown
    {
        return kind;
    }

    if looks_like_text(bytes) {
        FileKind::Text
    } else {
        FileKind::Binary
    }
}

pub fn looks_like_text(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    // UTF-16 text is common on Windows and legitimately contains NUL bytes.
    // Validate a declared BOM before the NUL check so ASCII-heavy UTF-16LE/BE
    // is not rejected as binary, while control-heavy or truncated UTF-16 stays
    // conservative.
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return looks_like_declared_utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return looks_like_declared_utf16(rest, false);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(rest).is_ok() && !has_control_bytes(rest);
    }
    if bytes.contains(&0) {
        return looks_like_bomless_utf16(bytes);
    }
    if std::str::from_utf8(bytes).is_ok() {
        return !has_control_bytes(bytes);
    }
    looks_like_gbk_text(bytes)
}

fn has_control_bytes(bytes: &[u8]) -> bool {
    bytes.iter().any(|&byte| {
        (byte < 0x20 && !matches!(byte, b'\t' | b'\n' | 0x0b | 0x0c | b'\r' | 0x1b)) || byte == 0x7f
    })
}

fn looks_like_declared_utf16(bytes: &[u8], little_endian: bool) -> bool {
    if !bytes.len().is_multiple_of(2) {
        return false;
    }
    let chunks = bytes.as_chunks::<2>().0;
    let mut index = 0usize;
    while index < chunks.len() {
        let unit = if little_endian {
            u16::from_le_bytes(chunks[index])
        } else {
            u16::from_be_bytes(chunks[index])
        };
        index += 1;
        let scalar = if (0xD800..=0xDBFF).contains(&unit) {
            if index >= chunks.len() {
                return false;
            }
            let low = if little_endian {
                u16::from_le_bytes(chunks[index])
            } else {
                u16::from_be_bytes(chunks[index])
            };
            index += 1;
            if !(0xDC00..=0xDFFF).contains(&low) {
                return false;
            }
            0x10000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(low) - 0xDC00)
        } else if (0xDC00..=0xDFFF).contains(&unit) {
            return false;
        } else {
            u32::from(unit)
        };
        let Some(ch) = char::from_u32(scalar) else {
            return false;
        };
        if ch.is_control() && !matches!(ch, '\n' | '\r' | '\t' | '\u{0b}' | '\u{0c}' | '\u{1b}') {
            return false;
        }
    }
    true
}

const GBK_SNIFF_BYTES: usize = 8192;
const GBK_MIN_BYTES: usize = 4;

/// Conservative extensionless legacy-Chinese text sniffing. Chardetng must
/// positively identify GBK, every sampled byte must decode cleanly, and the
/// decoded text must contain plausible printable content without controls,
/// replacement characters or private-use noise.
fn looks_like_gbk_text(bytes: &[u8]) -> bool {
    if bytes.len() < GBK_MIN_BYTES || bytes.contains(&0) || has_control_bytes(bytes) {
        return false;
    }
    let capped = &bytes[..bytes.len().min(GBK_SNIFF_BYTES)];
    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(capped, true);
    let guess = detector.guess(None, true);
    // Very short GBK samples are statistically ambiguous with other CJK
    // legacy encodings (for example "你好" is also valid EUC-KR). Accept those
    // CJK guesses only when the strict GBK decode below succeeds.
    let cjk_legacy_guess = guess == encoding_rs::GBK
        || guess == encoding_rs::EUC_KR
        || guess == encoding_rs::BIG5
        || guess == encoding_rs::SHIFT_JIS
        || guess == encoding_rs::EUC_JP;
    if !cjk_legacy_guess {
        return false;
    }
    // Only tolerate a multibyte sequence cut by the bounded sniff window.
    let max_trim = if bytes.len() > capped.len() {
        2.min(capped.len().saturating_sub(GBK_MIN_BYTES))
    } else {
        0
    };
    for trim in 0..=max_trim {
        let sample = &capped[..capped.len() - trim];
        let (text, had_errors) = encoding_rs::GBK.decode_without_bom_handling(sample);
        if had_errors {
            continue;
        }
        if plausible_gbk_text(&text) {
            return true;
        }
    }
    false
}

fn plausible_gbk_text(text: &str) -> bool {
    let mut chars = 0usize;
    let mut alphanumeric = 0usize;
    let mut non_ascii = 0usize;
    for ch in text.chars() {
        if ch == '\u{FFFD}' {
            return false;
        }
        if ch.is_control() {
            if matches!(ch, '\n' | '\r' | '\t' | '\u{0b}' | '\u{0c}' | '\u{1b}') {
                continue;
            }
            return false;
        }
        if ('\u{E000}'..='\u{F8FF}').contains(&ch) {
            return false;
        }
        chars += 1;
        if !ch.is_ascii() {
            non_ascii += 1;
        }
        if ch.is_alphanumeric() {
            alphanumeric += 1;
        }
    }
    chars >= 2
        && non_ascii >= 1
        && alphanumeric >= 1
        && alphanumeric.saturating_mul(10) >= chars.saturating_mul(5)
}

/// Mirror the decoder's conservative BOM-less UTF-16 heuristic: require an
/// asymmetric alternating-NUL pattern, valid surrogate pairs and no control
/// characters other than tab/newline/CR.
fn looks_like_bomless_utf16(bytes: &[u8]) -> bool {
    if bytes.len() < 4 || !bytes.len().is_multiple_of(2) || !bytes.contains(&0) {
        return false;
    }
    let units = bytes.len() / 2;
    let mut even_nuls = 0usize;
    let mut odd_nuls = 0usize;
    for pair in bytes.as_chunks::<2>().0 {
        if pair[0] == 0 {
            even_nuls += 1;
        }
        if pair[1] == 0 {
            odd_nuls += 1;
        }
    }
    let (dominant, other) = if odd_nuls > even_nuls {
        (odd_nuls, even_nuls)
    } else if even_nuls > odd_nuls {
        (even_nuls, odd_nuls)
    } else {
        return false;
    };
    if dominant < units.div_ceil(4) || dominant < other.saturating_mul(4) {
        return false;
    }
    let little_endian = odd_nuls > even_nuls;

    let chunks = bytes.as_chunks::<2>().0;
    let mut index = 0usize;
    while index < chunks.len() {
        let unit = if little_endian {
            u16::from_le_bytes(chunks[index])
        } else {
            u16::from_be_bytes(chunks[index])
        };
        index += 1;
        let scalar = if (0xD800..=0xDBFF).contains(&unit) {
            if index >= chunks.len() {
                return false;
            }
            let low = if little_endian {
                u16::from_le_bytes(chunks[index])
            } else {
                u16::from_be_bytes(chunks[index])
            };
            index += 1;
            if !(0xDC00..=0xDFFF).contains(&low) {
                return false;
            }
            0x10000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(low) - 0xDC00)
        } else if (0xDC00..=0xDFFF).contains(&unit) {
            return false;
        } else {
            u32::from(unit)
        };
        let Some(ch) = char::from_u32(scalar) else {
            return false;
        };
        if ch.is_control() && !matches!(ch, '\n' | '\r' | '\t') {
            return false;
        }
    }
    true
}

fn is_container_extension(kind: FileKind) -> bool {
    matches!(
        kind,
        FileKind::Zip
            | FileKind::SevenZip
            | FileKind::Tar
            | FileKind::Deb
            | FileKind::Rpm
            | FileKind::Iso
            | FileKind::Cpio
            | FileKind::Cab
            | FileKind::Xar
            | FileKind::Ar
            | FileKind::Pdf
            | FileKind::Ofd
            | FileKind::Docx
            | FileKind::Xlsx
            | FileKind::Pptx
            | FileKind::Office
            | FileKind::Squashfs
            | FileKind::Snap
            | FileKind::AppImage
            | FileKind::Flatpak
            | FileKind::Dmg
            | FileKind::Msix
            | FileKind::Aab
            | FileKind::Ext4
            | FileKind::Wim
            | FileKind::Vhd
            | FileKind::Vhdx
            | FileKind::Vmdk
            | FileKind::Qcow2
            | FileKind::AndroidSparse
            | FileKind::Erofs
            | FileKind::Odt
            | FileKind::Odp
            | FileKind::Ora
            | FileKind::Xps
            | FileKind::Visio
            | FileKind::Epub
            | FileKind::Gzip
            | FileKind::Zstd
            | FileKind::Bzip2
            | FileKind::Xz
            | FileKind::Lz4
            | FileKind::Lzma
            | FileKind::Snappy
            | FileKind::Msg
            | FileKind::Msi
            | FileKind::LegacyDoc
            | FileKind::LegacyPpt
    )
}

fn detect_cfb_kind(bytes: &[u8]) -> FileKind {
    if let Ok(cfb) = crate::diff::cfb::Cfb::parse(bytes) {
        let mut has_msi_streams = false;
        for entry in cfb.streams() {
            let name = entry.name.as_str();
            if name.eq_ignore_ascii_case("WordDocument") {
                return FileKind::LegacyDoc;
            }
            if name.eq_ignore_ascii_case("PowerPoint Document") {
                return FileKind::LegacyPpt;
            }
            if name.eq_ignore_ascii_case("__properties_version1.0")
                || name.starts_with("__substg1.0_")
                || name.starts_with("__recip_version1.0_")
                || name.starts_with("__attach_version1.0_")
            {
                return FileKind::Msg;
            }
            let decoded = crate::diff::msi::decode_stream_name(name);
            if decoded.eq_ignore_ascii_case("_StringPool")
                || decoded.eq_ignore_ascii_case("_StringData")
                || decoded.eq_ignore_ascii_case("_Columns")
                || decoded.eq_ignore_ascii_case("_Tables")
            {
                has_msi_streams = true;
            }
        }
        if has_msi_streams {
            return FileKind::Msi;
        }
    }
    let window = bytes.get(..bytes.len().min(65_536)).unwrap_or(bytes);
    if contains_utf16le(window, "WordDocument") {
        return FileKind::LegacyDoc;
    }
    if contains_utf16le(window, "PowerPoint Document") {
        return FileKind::LegacyPpt;
    }
    if contains_utf16le(window, "__properties_version1.0")
        || contains_utf16le(window, "__substg1.0_")
        || contains_utf16le(window, "__recip_version1.0_")
        || contains_utf16le(window, "__attach_version1.0_")
    {
        return FileKind::Msg;
    }
    if contains_utf16le(window, "_StringPool")
        || contains_utf16le(window, "_StringData")
        || contains_utf16le(window, "_Columns")
        || contains_utf16le(window, "_Tables")
    {
        return FileKind::Msi;
    }
    FileKind::Binary
}

fn contains_utf16le(haystack: &[u8], needle: &str) -> bool {
    let units = needle.encode_utf16().collect::<Vec<_>>();
    if units.is_empty() {
        return true;
    }
    let needle_len = units.len();
    if haystack.len() < needle_len.saturating_mul(2) {
        return false;
    }
    let last = haystack.len() - needle_len * 2;
    for start in (0..=last).step_by(2) {
        let mut matched = true;
        for (index, unit) in units.iter().enumerate() {
            let offset = start + index * 2;
            let Some(pair) = haystack.get(offset..offset + 2) else {
                matched = false;
                break;
            };
            if u16::from_le_bytes([pair[0], pair[1]]) != *unit {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}

/// Maps a lowercase file name to its broad kind without allocating.
fn kind_from_name(lower: &str) -> Option<FileKind> {
    if lower.ends_with(".super.img") || lower == "super.img" {
        return Some(FileKind::AndroidLp);
    }
    if lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.bz2")
        || lower.ends_with(".tbz2")
        || lower.ends_with(".tar.xz")
        || lower.ends_with(".txz")
        || lower.ends_with(".tar.zst")
        || lower.ends_with(".tzst")
        || lower.ends_with(".tar.lz4")
        || lower.ends_with(".tlz4")
    {
        return Some(FileKind::Tar);
    }

    let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or(lower);
    let kind = match ext {
        "json" | "json5" | "har" => FileKind::Json,
        "jsonl" | "ndjson" => FileKind::JsonLines,
        "properties" | "env" => FileKind::Properties,
        "srt" | "vtt" | "ass" | "ssa" => FileKind::Subtitle,
        "md" | "markdown" => FileKind::Markdown,
        "bson" => FileKind::Bson,
        "hcl" | "tf" | "tfvars" | "nomad" => FileKind::Hcl,
        "mid" | "midi" => FileKind::Midi,
        "npy" => FileKind::Numpy,
        "safetensors" => FileKind::Safetensors,
        "gguf" => FileKind::Gguf,
        "onnx" => FileKind::Onnx,
        "pt" | "pth" | "ckpt" => FileKind::PyTorch,
        "tflite" => FileKind::Tflite,
        "fbs" | "fb" | "flatbuffer" => FileKind::FlatBuffers,
        "glb" => FileKind::Glb,
        "pem" | "crt" | "cer" | "der" => FileKind::Certificate,
        "pdb" => FileKind::Pdb,
        "evtx" => FileKind::Evtx,
        "lzma" => FileKind::Lzma,
        "sz" | "snappy" => FileKind::Snappy,
        "ipynb" => FileKind::Notebook,
        "yaml" | "yml" => FileKind::Yaml,
        "toml" => FileKind::Toml,
        "ini" | "cfg" | "conf" => FileKind::Ini,
        "xml" | "svg" => FileKind::Xml,
        "html" | "htm" => FileKind::Html,
        "plist" => FileKind::Plist,
        "pkl" | "pickle" => FileKind::Pickle,
        "mo" | "gmo" => FileKind::Mo,
        "wasm" => FileKind::Wasm,
        "class" => FileKind::JavaClass,
        "pyc" | "pyo" => FileKind::Pyc,
        "luac" => FileKind::LuaBytecode,
        "netmodule" | "winmd" => FileKind::DotNetMetadata,
        "dex" => FileKind::Dex,
        "db" | "sqlite" | "sqlite3" => FileKind::Sqlite,
        "exe" | "dll" | "so" | "dylib" | "elf" | "macho" | "o" => FileKind::Executable,
        "ttf" | "otf" | "ttc" | "woff" | "woff2" => FileKind::Font,
        "csv" | "tsv" => FileKind::Csv,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "avif" | "heic"
        | "heif" => FileKind::Image,
        "ico" | "cur" => FileKind::Ico,
        "psd" | "psb" => FileKind::Psd,
        "ora" => FileKind::Ora,
        "xps" | "oxps" => FileKind::Xps,
        "vsdx" | "vsdm" | "vssdx" | "vssx" | "vstx" => FileKind::Visio,
        "exr" => FileKind::Exr,
        "mp3" | "flac" | "ogg" | "oga" | "m4a" | "wav" | "aac" | "opus" | "wma" | "aiff"
        | "ape" => FileKind::Audio,
        "pdf" => FileKind::Pdf,
        "ofd" => FileKind::Ofd,
        "docx" => FileKind::Docx,
        "doc" => FileKind::LegacyDoc,
        "xlsx" | "xlsm" | "xls" | "ods" => FileKind::Xlsx,
        "pptx" => FileKind::Pptx,
        "ppt" => FileKind::LegacyPpt,
        "msg" => FileKind::Msg,
        "msi" => FileKind::Msi,
        "odt" => FileKind::Odt,
        "odp" => FileKind::Odp,
        "epub" => FileKind::Epub,
        "rtf" => FileKind::Rtf,
        "eml" | "email" => FileKind::Eml,
        "squashfs" | "sqfs" | "sfs" => FileKind::Squashfs,
        "snap" => FileKind::Snap,
        "appimage" => FileKind::AppImage,
        "flatpak" | "flatpakref" | "flatpakrepo" => FileKind::Flatpak,
        "dmg" => FileKind::Dmg,
        "msix" | "appx" => FileKind::Msix,
        "aab" => FileKind::Aab,
        "ext4" => FileKind::Ext4,
        "wim" | "swm" | "esd" | "esf" => FileKind::Wim,
        "vhd" => FileKind::Vhd,
        "vhdx" => FileKind::Vhdx,
        "vmdk" => FileKind::Vmdk,
        "qcow2" | "qcow" => FileKind::Qcow2,
        "simg" => FileKind::AndroidSparse,
        "erofs" => FileKind::Erofs,
        "parquet" => FileKind::Parquet,
        "avro" => FileKind::Avro,
        "orc" => FileKind::Orc,
        "arrow" | "arrows" | "ipc" => FileKind::ArrowIpc,
        "h5" | "hdf5" | "hdf" | "he5" => FileKind::Hdf5,
        "duckdb" | "ddb" => FileKind::DuckDb,
        "rdb" => FileKind::RedisRdb,
        "lmdb" => FileKind::Lmdb,
        "bdb" => FileKind::BerkeleyDb,
        "sst" | "ldb" => FileKind::RocksDbSstable,
        "cbor" => FileKind::Cbor,
        "msgpack" | "mpack" => FileKind::MessagePack,
        "pb" | "protobuf" | "pbf" => FileKind::Protobuf,
        "mp4" | "m4v" | "mkv" | "webm" | "mov" | "avi" | "wmv" | "flv" => FileKind::Video,
        "zip" | "jar" | "apk" | "whl" => FileKind::Zip,
        "7z" => FileKind::SevenZip,
        "rar" => FileKind::Rar,
        "fat" | "ima" => FileKind::Fat,
        "ntfs" => FileKind::Ntfs,
        "hfs" | "hfsx" | "hfsplus" => FileKind::Hfs,
        "udf" => FileKind::Udf,
        "exfat" => FileKind::Exfat,
        "lp" => FileKind::AndroidLp,
        "tar" | "tgz" => FileKind::Tar,
        "deb" => FileKind::Deb,
        "rpm" => FileKind::Rpm,
        "iso" => FileKind::Iso,
        "cpio" => FileKind::Cpio,
        "cab" => FileKind::Cab,
        "xar" | "pkg" => FileKind::Xar,
        "a" | "ar" | "lib" => FileKind::Ar,
        "gz" => FileKind::Gzip,
        "ipk" => FileKind::Gzip,
        "zst" => FileKind::Zstd,
        "bz2" => FileKind::Bzip2,
        "xz" => FileKind::Xz,
        "lz4" => FileKind::Lz4,
        "txt" | "text" | "rst" | "log" | "css" | "scss" | "sass" | "less" | "js" | "jsx"
        | "mjs" | "cjs" | "ts" | "tsx" | "vue" | "svelte" | "rs" | "py" | "pyi" | "rb" | "go"
        | "java" | "kt" | "kts" | "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "cs"
        | "php" | "swift" | "m" | "mm" | "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd"
        | "sql" | "graphql" | "gql" | "proto" | "gradle" | "lock" | "gitignore" | "dockerfile"
        | "makefile" | "cmake" | "tex" | "lua" | "r" | "dart" | "scala" | "clj" | "ex" | "exs"
        | "erl" | "hs" | "zig" | "nim" | "v" | "sol" | "asm" | "s" | "reg" => FileKind::Text,
        "bin" | "dat" => FileKind::Binary,
        _ => FileKind::Unknown,
    };
    Some(kind)
}

fn is_snappy_framed(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\xff\x06\x00\x00sNaPpY")
}

fn is_pytorch_extension(lower_name: &str) -> bool {
    lower_name.ends_with(".pt") || lower_name.ends_with(".pth") || lower_name.ends_with(".ckpt")
}

fn is_pem_certificate(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let trimmed = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .map(|index| &bytes[index..])
        .unwrap_or(bytes);
    trimmed.starts_with(b"-----BEGIN CERTIFICATE-----")
        || trimmed.starts_with(b"-----BEGIN TRUSTED CERTIFICATE-----")
}

fn is_ssh_public_key(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    for raw_line in bytes.split(|&byte| byte == b'\n') {
        let Ok(line) = std::str::from_utf8(raw_line) else {
            return false;
        };
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        return is_ssh_public_key_line(line);
    }
    false
}

fn is_ssh_public_key_line(line: &str) -> bool {
    let Some((first, after_first)) = next_ssh_field(line, 0) else {
        return false;
    };
    let Some((second, after_second)) = next_ssh_field(line, after_first) else {
        return false;
    };
    if is_ssh_key_type(first) && is_ssh_key_blob(second) {
        return true;
    }
    if !is_ssh_option_list(first) || !is_ssh_key_type(second) {
        return false;
    }
    let Some((third, _)) = next_ssh_field(line, after_second) else {
        return false;
    };
    is_ssh_key_blob(third)
}

/// Split the next whitespace-delimited field, keeping quoted option values
/// (for example `command="echo hi"`) together.
fn next_ssh_field(line: &str, mut position: usize) -> Option<(&str, usize)> {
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

fn is_ssh_key_type(token: &str) -> bool {
    openssh_key::is_known_key_type(token)
}

fn is_ssh_key_blob(token: &str) -> bool {
    token.len() > 20
        && token
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '='))
        && openssh_key::is_valid_known_key_blob(token)
}

fn is_ssh_option_list(token: &str) -> bool {
    if token.starts_with('"') {
        return false;
    }
    let mut segments: [&str; 32] = [""; 32];
    let mut segment_count = 0usize;
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (index, ch) in token.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                if segment_count >= 32 {
                    return false;
                }
                segments[segment_count] = &token[start..index];
                segment_count += 1;
                start = index + 1;
            }
            _ => {}
        }
    }
    if in_quotes || escaped || segment_count >= 32 {
        return false;
    }
    segments[segment_count] = &token[start..];
    segments[..=segment_count].iter().all(|segment| {
        let (name, has_value) = match segment.split_once('=') {
            Some((name, value)) => (name, !value.is_empty()),
            None => (*segment, false),
        };
        if name.is_empty()
            || !name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        {
            return false;
        }
        has_value
            || matches!(
                name,
                "cert-authority"
                    | "restrict"
                    | "no-agent-forwarding"
                    | "no-port-forwarding"
                    | "no-pty"
                    | "no-touch-required"
                    | "no-user-rc"
                    | "no-X11-forwarding"
                    | "verify-required"
            )
    })
}

fn is_git_index(bytes: &[u8]) -> bool {
    if bytes.len() < 8 || !bytes.starts_with(b"DIRC") {
        return false;
    }
    let version = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    (2..=4).contains(&version)
}

fn is_bzip2(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes.starts_with(b"BZh") && matches!(bytes[3], b'1'..=b'9')
}

fn is_orc(bytes: &[u8]) -> bool {
    // "ORC" alone matches ordinary text such as "ORCHESTRA"; the real header
    // is followed by a small non-printable version byte.
    bytes.len() >= 4 && bytes.starts_with(b"ORC") && bytes[3] < 0x20
}

fn is_xml(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if bytes.starts_with(b"<?xml") {
        return true;
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return has_xml_utf16_prefix(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return has_xml_utf16_prefix(rest, false);
    }
    false
}

fn has_xml_utf16_prefix(bytes: &[u8], little_endian: bool) -> bool {
    let prefix = b"<?xml";
    if bytes.len() < prefix.len() * 2 {
        return false;
    }
    prefix.iter().enumerate().all(|(index, expected)| {
        let unit = if little_endian {
            u16::from_le_bytes([bytes[index * 2], bytes[index * 2 + 1]])
        } else {
            u16::from_be_bytes([bytes[index * 2], bytes[index * 2 + 1]])
        };
        unit == u16::from(*expected)
    })
}

const IMAGE_FTYP_BRANDS: [&[u8]; 13] = [
    b"avif", b"avis", b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs",
    b"mif1", b"msf1", b"heif",
];
const AUDIO_FTYP_BRANDS: [&[u8]; 3] = [b"M4A ", b"M4B ", b"M4P "];

fn is_image_ftyp(bytes: &[u8]) -> bool {
    ftyp_has_brand(bytes, &IMAGE_FTYP_BRANDS)
}

fn is_audio_ftyp(bytes: &[u8]) -> bool {
    ftyp_has_brand(bytes, &AUDIO_FTYP_BRANDS)
}

fn ftyp_has_brand(bytes: &[u8], brands: &[&[u8]]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    if ftyp_brand_matches(brands, &bytes[8..12]) {
        return true;
    }
    let declared = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let limit = if declared >= 16 {
        declared.min(bytes.len())
    } else {
        bytes.len()
    };
    let limit = limit.min(16 + 64);
    if limit <= 16 {
        return false;
    }
    bytes[16..limit]
        .as_chunks::<4>()
        .0
        .iter()
        .any(|brand| ftyp_brand_matches(brands, brand))
}

fn ftyp_brand_matches(brands: &[&[u8]], brand: &[u8]) -> bool {
    brands.contains(&brand)
}

fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}
fn is_jpeg(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\xFF\xD8\xFF")
}
fn is_gif(bytes: &[u8]) -> bool {
    bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")
}
fn is_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP"
}
fn is_wav(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WAVE"
}
fn is_avi(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"AVI "
}
fn is_flac(bytes: &[u8]) -> bool {
    bytes.starts_with(b"fLaC")
}
fn is_ogg(bytes: &[u8]) -> bool {
    bytes.len() >= 5 && bytes.starts_with(b"OggS") && bytes[4] == 0
}
fn is_aiff(bytes: &[u8]) -> bool {
    bytes.len() >= 12
        && bytes.starts_with(b"FORM")
        && (&bytes[8..12] == b"AIFF" || &bytes[8..12] == b"AIFC")
}
fn is_id3(bytes: &[u8]) -> bool {
    bytes.len() >= 10
        && bytes.starts_with(b"ID3")
        && matches!(bytes[3], 2..=4)
        && bytes[4] != 0xFF
        && (bytes[5] & 0x0F) == 0
        && bytes[6..10].iter().all(|byte| byte & 0x80 == 0)
}
fn is_bmp(bytes: &[u8]) -> bool {
    // "BM" alone matches ordinary text such as "BMW ...". A real bitmap has a
    // DIB header with one of the standard sizes.
    if bytes.len() < 18 || !bytes.starts_with(b"BM") {
        return false;
    }
    let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
    matches!(dib_size, 12 | 40 | 52 | 56 | 64 | 108 | 124)
}
fn is_tiff(bytes: &[u8]) -> bool {
    bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*")
}
fn is_zip(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"PK\x07\x08")
}

fn is_ora(bytes: &[u8]) -> bool {
    if !is_zip(bytes) {
        return false;
    }
    let header = &bytes[..bytes.len().min(DETECT_HEADER_BYTES)];
    header
        .windows(b"image/openraster".len())
        .any(|window| window == b"image/openraster")
}

fn header_contains(header: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && header.len() >= needle.len()
        && header.windows(needle.len()).any(|window| window == needle)
}

fn is_xps(bytes: &[u8]) -> bool {
    if !is_zip(bytes) {
        return false;
    }
    let header = &bytes[..bytes.len().min(DETECT_HEADER_BYTES)];
    // OpenXPS namespaces are unambiguous even if `[Content_Types].xml` is
    // compressed later in the package. Otherwise require the OPC content-types
    // part plus a FixedDocumentSequence/FixedDocument/FixedPage marker.
    if header_contains(header, b"schemas.openxps.org/oxps")
        || header_contains(header, b"schemas.microsoft.com/xps")
    {
        return true;
    }
    if !header_contains(header, b"[Content_Types].xml") {
        return false;
    }
    header_contains(header, b"FixedDocumentSequence")
        || header_contains(header, b"FixedDocument")
        || header_contains(header, b"FixedPage")
        || header_contains(header, b".fdseq")
        || header_contains(header, b".fxml")
}

fn is_visio(bytes: &[u8]) -> bool {
    if !is_zip(bytes) {
        return false;
    }
    let header = &bytes[..bytes.len().min(DETECT_HEADER_BYTES)];
    header_contains(header, b"visio/document.xml")
        || header_contains(header, b"visio/pages/pages.xml")
        || header_contains(header, b"visio/pages/page")
        || (header_contains(header, b"visio/")
            && header_contains(header, b"[Content_Types].xml")
            && (header_contains(header, b"visio/masters")
                || header_contains(header, b"visio/theme")
                || header_contains(header, b"visio/media")))
}

fn is_font(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"ttcf") || bytes.starts_with(b"wOFF") || bytes.starts_with(b"wOF2") {
        return true;
    }
    // SFNT (TrueType/OpenType/`true`/`typ1`) starts with a table directory.
    // Validate its search parameters instead of accepting any text beginning
    // with the word "true".
    is_sfnt(bytes)
}

fn is_sfnt(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    let magic = &bytes[..4];
    if !(magic == [0x00, 0x01, 0x00, 0x00]
        || magic == *b"OTTO"
        || magic == *b"true"
        || magic == *b"typ1")
    {
        return false;
    }
    let tables = u32::from(u16::from_be_bytes([bytes[4], bytes[5]]));
    if tables == 0 || tables > 64 {
        return false;
    }
    let power = 1u32 << (31 - tables.leading_zeros());
    let search_range = u32::from(u16::from_be_bytes([bytes[6], bytes[7]]));
    let entry_selector = u32::from(u16::from_be_bytes([bytes[8], bytes[9]]));
    let range_shift = u32::from(u16::from_be_bytes([bytes[10], bytes[11]]));
    search_range == power * 16
        && entry_selector == power.trailing_zeros()
        && range_shift == tables * 16 - search_range
}

fn is_executable(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"\x7fELF") {
        return true;
    }
    if bytes.len() >= 0x40 && bytes.starts_with(b"MZ") {
        let offset =
            u32::from_le_bytes([bytes[0x3c], bytes[0x3d], bytes[0x3e], bytes[0x3f]]) as usize;
        if offset
            .checked_add(4)
            .is_some_and(|end| end <= bytes.len() && &bytes[offset..end] == b"PE\0\0")
        {
            return true;
        }
    }
    const MACHO_MAGICS: [[u8; 4]; 8] = [
        [0xFE, 0xED, 0xFA, 0xCE],
        [0xFE, 0xED, 0xFA, 0xCF],
        [0xCE, 0xFA, 0xED, 0xFE],
        [0xCF, 0xFA, 0xED, 0xFE],
        [0xCA, 0xFE, 0xBA, 0xBE],
        [0xBE, 0xBA, 0xFE, 0xCA],
        [0xCA, 0xFE, 0xBA, 0xBF],
        [0xBF, 0xBA, 0xFE, 0xCA],
    ];
    MACHO_MAGICS.iter().any(|magic| bytes.starts_with(magic))
}

#[cfg(test)]
#[path = "../tests/unit/detect.rs"]
mod tests;
