use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const MAGIC: &[u8] = b"DIRC";
const MAX_ENTRIES: usize = 1_000_000;
const SHA1_LEN: usize = 20;
const SHA256_LEN: usize = 32;
/// Ten 32-bit stat fields before the object name and flags.
const FIXED_ENTRY_PREFIX: usize = 40;
const FLAG_ASSUME_VALID: u16 = 0x8000;
const FLAG_EXTENDED: u16 = 0x4000;
const FLAG_STAGE_SHIFT: u16 = 12;
const FLAG_NAME_MASK: u16 = 0x0fff;
const EXT_FLAG_SKIP_WORKTREE: u16 = 0x4000;
const EXT_FLAG_INTENT_TO_ADD: u16 = 0x2000;
const EXT_FLAG_RESERVED: u16 = 0x8000 | 0x1fff;

/// Parse a Git index (`.git/index`) into a semantic model.
///
/// Entries are sorted by raw path bytes and stage so index ordering changes do
/// not create noise. Paths, modes, stages, flags, blob hashes and stat metadata
/// are exposed; checksum and extension framing are validated, while extension
/// payloads and entry padding remain outside the model.
pub fn parse_git_index(bytes: &[u8]) -> Result<Value, String> {
    let (version, count) = parse_header(bytes)?;
    match parse_entries(bytes, version, count, SHA1_LEN) {
        Ok(value) => Ok(value),
        Err(sha1_error) => match parse_entries(bytes, version, count, SHA256_LEN) {
            Ok(value) => Ok(value),
            Err(_) => Err(sha1_error),
        },
    }
}

fn parse_header(bytes: &[u8]) -> Result<(u32, usize), String> {
    let mut reader = Reader::new(bytes);
    if reader.bytes(4)? != MAGIC {
        return Err("invalid Git index magic".to_string());
    }
    let version = reader.u32()?;
    if !(2..=4).contains(&version) {
        return Err(format!("unsupported Git index version {version}"));
    }
    let count = reader.u32()?;
    if count > MAX_ENTRIES as u32 {
        return Err("Git index entry count is too large".to_string());
    }
    Ok((version, count as usize))
}

fn parse_entries(
    bytes: &[u8],
    version: u32,
    count: usize,
    hash_len: usize,
) -> Result<Value, String> {
    let checksum_start = bytes
        .len()
        .checked_sub(hash_len)
        .filter(|start| *start >= 12)
        .ok_or_else(|| "truncated Git index".to_string())?;
    let minimum_size = 12usize
        .checked_add(
            count
                .checked_mul(FIXED_ENTRY_PREFIX + hash_len + 2)
                .ok_or_else(|| "Git index size overflow".to_string())?,
        )
        .and_then(|size| size.checked_add(hash_len))
        .ok_or_else(|| "Git index size overflow".to_string())?;
    if bytes.len() < minimum_size {
        return Err("truncated Git index".to_string());
    }

    let mut reader = Reader::new(bytes);
    reader.position = 12;
    let mut previous_path = Vec::new();
    let mut records = Vec::with_capacity(count);
    for _ in 0..count {
        let start = reader.position;
        let ctime = reader.u32()?;
        let ctime_nano = reader.u32()?;
        let mtime = reader.u32()?;
        let mtime_nano = reader.u32()?;
        let dev = reader.u32()?;
        let inode = reader.u32()?;
        let mode = reader.u32()?;
        let uid = reader.u32()?;
        let gid = reader.u32()?;
        let size = reader.u32()?;
        let oid = reader.bytes(hash_len)?;
        let flags = reader.u16()?;
        if version == 2 && flags & FLAG_EXTENDED != 0 {
            return Err("Git index v2 entry has the extended flag set".to_string());
        }
        let extended_flags = if flags & FLAG_EXTENDED != 0 {
            let extended = reader.u16()?;
            if extended & EXT_FLAG_RESERVED != 0 {
                return Err(format!("invalid Git index extended flags 0x{extended:04x}"));
            }
            Some(extended)
        } else {
            None
        };

        let path_length = (flags & FLAG_NAME_MASK) as usize;
        let raw_path = if version == 4 {
            let strip = reader.varint()?;
            if strip > previous_path.len() {
                return Err("malformed Git index v4 path prefix".to_string());
            }
            let suffix = reader.cstring()?;
            let mut path = Vec::with_capacity(previous_path.len() - strip + suffix.len());
            path.extend_from_slice(&previous_path[..previous_path.len() - strip]);
            path.extend_from_slice(suffix);
            validate_path_length(path_length, path.len())?;
            path
        } else {
            let path = if path_length == FLAG_NAME_MASK as usize {
                reader.cstring()?.to_vec()
            } else {
                reader.bytes(path_length)?.to_vec()
            };
            if path_length == FLAG_NAME_MASK as usize {
                if path.len() < FLAG_NAME_MASK as usize {
                    return Err("malformed Git index path length".to_string());
                }
            } else {
                let terminator = reader.u8()?;
                if terminator != 0 {
                    return Err("Git index entry path is not NUL-terminated".to_string());
                }
            }
            let used = reader.position - start;
            let padded = used
                .checked_add(7)
                .ok_or_else(|| "Git index size overflow".to_string())?
                & !7;
            let padding = reader.bytes(padded - used)?;
            if padding.iter().any(|&byte| byte != 0) {
                return Err("non-zero Git index entry padding".to_string());
            }
            path
        };
        validate_path(&raw_path, mode)?;
        if version == 4 {
            previous_path = raw_path.clone();
        }

        let stage = ((flags >> FLAG_STAGE_SHIFT) & 3) as u8;
        let mut entry = Map::new();
        entry.insert(
            "path".to_string(),
            Value::String(String::from_utf8_lossy(&raw_path).into_owned()),
        );
        entry.insert("mode".to_string(), Value::String(format!("{mode:06o}")));
        entry.insert("stage".to_string(), Value::from(stage));
        entry.insert("flags".to_string(), Value::from(flags));
        entry.insert(
            "assume_valid".to_string(),
            Value::Bool(flags & FLAG_ASSUME_VALID != 0),
        );
        entry.insert(
            "skip_worktree".to_string(),
            Value::Bool(
                extended_flags.is_some_and(|extended| extended & EXT_FLAG_SKIP_WORKTREE != 0),
            ),
        );
        entry.insert(
            "intent_to_add".to_string(),
            Value::Bool(
                extended_flags.is_some_and(|extended| extended & EXT_FLAG_INTENT_TO_ADD != 0),
            ),
        );
        if let Some(extended) = extended_flags {
            entry.insert("extended_flags".to_string(), Value::from(extended));
        }
        entry.insert("sha".to_string(), Value::String(hex(oid)));
        entry.insert("size".to_string(), Value::from(size));
        entry.insert("ctime".to_string(), Value::from(ctime));
        entry.insert("ctime_nano".to_string(), Value::from(ctime_nano));
        entry.insert("mtime".to_string(), Value::from(mtime));
        entry.insert("mtime_nano".to_string(), Value::from(mtime_nano));
        entry.insert("uid".to_string(), Value::from(uid));
        entry.insert("gid".to_string(), Value::from(gid));
        entry.insert("inode".to_string(), Value::from(inode));
        entry.insert("device".to_string(), Value::from(dev));
        records.push(EntryRecord {
            path: raw_path,
            stage,
            oid: oid.to_vec(),
            value: Value::Object(entry),
        });
    }
    if reader.position > checksum_start {
        return Err("Git index entries overlap checksum".to_string());
    }
    validate_extensions(bytes, reader.position, checksum_start)?;
    validate_checksum(bytes, checksum_start, hash_len)?;

    records.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then(left.stage.cmp(&right.stage))
            .then_with(|| left.oid.cmp(&right.oid))
    });
    let entries: Vec<Value> = records.into_iter().map(|record| record.value).collect();
    let object_format = if hash_len == SHA1_LEN {
        "sha1"
    } else {
        "sha256"
    };
    Ok(json!({
        "format": "git-index",
        "version": version,
        "object_format": object_format,
        "entries": entries,
    }))
}

struct EntryRecord {
    path: Vec<u8>,
    stage: u8,
    oid: Vec<u8>,
    value: Value,
}

fn validate_path_length(declared: usize, actual: usize) -> Result<(), String> {
    if declared == FLAG_NAME_MASK as usize {
        if actual < declared {
            return Err("malformed Git index path length".to_string());
        }
    } else if declared != actual {
        return Err("malformed Git index path length".to_string());
    }
    Ok(())
}

fn validate_path(path: &[u8], mode: u32) -> Result<(), String> {
    if path.is_empty() {
        return Err("Git index entry has an empty path".to_string());
    }
    if path[0] == b'/' {
        return Err("Git index entry path is absolute".to_string());
    }
    let trailing_slash = path.last() == Some(&b'/');
    if trailing_slash && (mode & 0o170000) != 0o040000 {
        return Err("Git index entry path has a trailing slash".to_string());
    }
    let body = if trailing_slash {
        &path[..path.len() - 1]
    } else {
        path
    };
    if body.is_empty() {
        return Err("Git index entry has an empty path".to_string());
    }
    for component in body.split(|&byte| byte == b'/') {
        if component.is_empty() || component == b"." || component == b".." || component == b".git" {
            return Err("Git index entry path contains an invalid component".to_string());
        }
    }
    Ok(())
}

fn validate_extensions(
    bytes: &[u8],
    mut position: usize,
    checksum_start: usize,
) -> Result<(), String> {
    while position < checksum_start {
        if checksum_start - position < 8 {
            return Err("truncated Git index extension header".to_string());
        }
        let signature = &bytes[position..position + 4];
        let size = u32::from_be_bytes([
            bytes[position + 4],
            bytes[position + 5],
            bytes[position + 6],
            bytes[position + 7],
        ]) as usize;
        position += 8;
        let end = position
            .checked_add(size)
            .filter(|end| *end <= checksum_start)
            .ok_or_else(|| "truncated Git index extension data".to_string())?;
        if !signature[0].is_ascii_alphabetic() {
            return Err("invalid Git index extension signature".to_string());
        }
        if signature == b"link" {
            return Err("split Git index is not supported".to_string());
        }
        if signature[0].is_ascii_lowercase() && signature != b"sdir" {
            return Err(format!(
                "unsupported mandatory Git index extension {}",
                String::from_utf8_lossy(signature)
            ));
        }
        position = end;
    }
    Ok(())
}

fn validate_checksum(bytes: &[u8], checksum_start: usize, hash_len: usize) -> Result<(), String> {
    let trailer = &bytes[checksum_start..];
    if trailer.len() != hash_len {
        return Err("truncated Git index checksum".to_string());
    }
    // Git's index.skipHash leaves an all-zero checksum; accept it as Git does.
    if trailer.iter().all(|&byte| byte == 0) {
        return Ok(());
    }
    let content = &bytes[..checksum_start];
    let expected = if hash_len == SHA1_LEN {
        sha1_digest(content).to_vec()
    } else {
        Sha256::digest(content).to_vec()
    };
    if trailer != expected.as_slice() {
        return Err("Git index checksum mismatch".to_string());
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

pub(crate) fn sha1_digest(data: &[u8]) -> [u8; SHA1_LEN] {
    let mut state = [
        0x6745_2301u32,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let (chunks, remainder) = data.as_chunks::<64>();
    for chunk in chunks {
        sha1_compress(&mut state, chunk);
    }
    let mut tail = [0u8; 128];
    tail[..remainder.len()].copy_from_slice(remainder);
    tail[remainder.len()] = 0x80;
    let tail_len = if remainder.len() < 56 { 64 } else { 128 };
    let bit_len = (data.len() as u64).wrapping_mul(8);
    tail[tail_len - 8..tail_len].copy_from_slice(&bit_len.to_be_bytes());
    let (tail_chunks, _) = tail[..tail_len].as_chunks::<64>();
    for chunk in tail_chunks {
        sha1_compress(&mut state, chunk);
    }
    let mut digest = [0u8; SHA1_LEN];
    for (index, word) in state.iter().enumerate() {
        digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

fn sha1_compress(state: &mut [u32; 5], chunk: &[u8]) {
    debug_assert_eq!(chunk.len(), 64);
    let mut words = [0u32; 80];
    for (index, word) in words[..16].iter_mut().enumerate() {
        let offset = index * 4;
        *word = u32::from_be_bytes([
            chunk[offset],
            chunk[offset + 1],
            chunk[offset + 2],
            chunk[offset + 3],
        ]);
    }
    for index in 16..80 {
        words[index] =
            (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                .rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = *state;
    for (index, &word) in words.iter().enumerate() {
        let (f, k) = match index {
            0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
            20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
            _ => (b ^ c ^ d, 0xca62_c1d6),
        };
        let temp = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(word);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = temp;
    }
    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
}

struct Reader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn u8(&mut self) -> Result<u8, String> {
        let byte = *self
            .data
            .get(self.position)
            .ok_or_else(|| "truncated Git index".to_string())?;
        self.position += 1;
        Ok(byte)
    }

    fn u16(&mut self) -> Result<u16, String> {
        let bytes = self.bytes(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.bytes(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn bytes(&mut self, count: usize) -> Result<&'a [u8], String> {
        let end = self
            .position
            .checked_add(count)
            .ok_or_else(|| "Git index size overflow".to_string())?;
        let slice = self
            .data
            .get(self.position..end)
            .ok_or_else(|| "truncated Git index".to_string())?;
        self.position = end;
        Ok(slice)
    }

    fn cstring(&mut self) -> Result<&'a [u8], String> {
        let start = self.position;
        while let Some(&byte) = self.data.get(self.position) {
            if byte == 0 {
                let value = &self.data[start..self.position];
                self.position += 1;
                return Ok(value);
            }
            self.position += 1;
        }
        Err("unterminated Git index path".to_string())
    }

    fn varint(&mut self) -> Result<usize, String> {
        let mut byte = self.u8()?;
        let mut value = u64::from(byte & 0x7f);
        while byte & 0x80 != 0 {
            value = value
                .checked_add(1)
                .ok_or_else(|| "Git index varint overflow".to_string())?;
            if value > (u64::MAX >> 7) {
                return Err("Git index varint overflow".to_string());
            }
            byte = self.u8()?;
            value = (value << 7) + u64::from(byte & 0x7f);
        }
        usize::try_from(value).map_err(|_| "Git index varint overflow".to_string())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/git_index.rs"]
mod tests;
