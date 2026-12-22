use crate::diff::documents_extra::{entry_inventory, hex, unzip};
use crate::diff::{serialization, structured};
use crate::model::FileKind;
use backhand::traits::filesystem::BackhandInnerNode;
use backhand::{FilesystemReader, FilesystemReaderTrait};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::{BufReader, Cursor, Read as _, Write as _};
use std::panic::{AssertUnwindSafe, catch_unwind};

const MAX_STORED_FILE_BYTES: usize = 8 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 256 * 1024;
const MAX_PACKAGE_ENTRIES: usize = 100_000;
const MAX_EXT4_DEPTH: usize = 256;
const MAX_EXT4_DIR_BYTES: u64 = 8 * 1024 * 1024;
const MAX_EXT4_SYMLINK_BYTES: u64 = 64 * 1024;
const MAX_EXT4_XATTRS: usize = 4096;
const MAX_EXT4_XATTR_BYTES: usize = 1024 * 1024;
const MAX_FLATPAK_STRING_BYTES: usize = 4096;
const MAX_FLATPAK_STRINGS: usize = 512;
const MAX_FLATPAK_MATCHES: usize = 1024;
const MAX_FLATPAK_METADATA_FIELDS: usize = 256;
const MAX_DMG_PLIST_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DMG_BLOCK_MAPS: usize = 4096;
const FLATPAK_METADATA_KEYS: &[&str] = &[
    "name",
    "runtime",
    "sdk",
    "command",
    "branch",
    "arch",
    "id",
    "app-id",
    "runtime-id",
    "sdk-id",
    "tags",
    "finish-args",
    "shared",
    "sockets",
    "devices",
    "features",
    "persistent",
    "organization",
    "comment",
    "description",
    "homepage",
    "license",
    "version",
    "title",
    "summary",
    "type",
    "default-branch",
    "collection-id",
    "runtime-commit",
    "sdk-commit",
    "app-commit",
];

pub fn parse_squashfs(bytes: &[u8]) -> Result<Value, String> {
    parse_squashfs_offset(bytes, "squashfs", 0)
}

pub fn parse_snap(bytes: &[u8]) -> Result<Value, String> {
    parse_squashfs_offset(bytes, "snap", 0)
}

pub fn parse_appimage(bytes: &[u8]) -> Result<Value, String> {
    let offset =
        appimage_offset(bytes).ok_or_else(|| "appimage: no SquashFS payload found".to_string())?;
    parse_squashfs_offset(bytes, "appimage", offset)
}

fn appimage_offset(bytes: &[u8]) -> Option<u64> {
    if !bytes.starts_with(b"\x7fELF") {
        return None;
    }
    let start = bytes.len().min(64);
    bytes[start..]
        .windows(4)
        .position(|window| window == b"hsqs")
        .map(|position| (start + position) as u64)
}

fn parse_squashfs_offset(bytes: &[u8], format: &str, offset: u64) -> Result<Value, String> {
    let reader =
        FilesystemReader::from_reader_with_offset(BufReader::new(Cursor::new(bytes)), offset)
            .map_err(|error| format!("{format}: {error}"))?;
    let mut entries: Vec<(String, Value)> = Vec::new();
    let mut snap_meta = Value::Null;
    for node in FilesystemReaderTrait::files(&reader) {
        if entries.len() >= MAX_PACKAGE_ENTRIES {
            return Err(format!(
                "{format}: filesystem entry count exceeds the {MAX_PACKAGE_ENTRIES} entry limit"
            ));
        }
        let path = node.fullpath.to_string_lossy().replace('\\', "/");
        if path.len() > MAX_FLATPAK_STRING_BYTES * 8 {
            return Err(format!("{format}: filesystem path is too long"));
        }
        let header = node.header;
        let mut entry = Map::new();
        entry.insert(
            "mode".to_string(),
            Value::String(format!("{:04o}", header.permissions & 0o7777)),
        );
        entry.insert("uid".to_string(), json!(header.uid));
        entry.insert("gid".to_string(), json!(header.gid));
        entry.insert("mtime".to_string(), json!(header.mtime));
        match node.inner {
            BackhandInnerNode::File(file) => {
                let size = file.file_len();
                entry.insert("type".to_string(), Value::String("file".to_string()));
                entry.insert("size".to_string(), json!(size));
                if size <= MAX_STORED_FILE_BYTES {
                    let data = reader
                        .file_data(&file)
                        .map_err(|error| format!("{format}: read {path}: {error}"))?;
                    entry.insert(
                        "sha256".to_string(),
                        Value::String(hex(&Sha256::digest(&data))),
                    );
                    if let Some(text) = text_payload(&data) {
                        if path.ends_with("meta/snap.yaml")
                            && let Ok(yaml) = serde_yaml::from_slice::<serde_yaml::Value>(&data)
                        {
                            snap_meta = serde_json::to_value(yaml).unwrap_or(Value::Null);
                        }
                        entry.insert("text".to_string(), Value::String(text));
                    }
                } else {
                    // Omitting the content made two images with a changed
                    // large file compare equal. Fall back to a binary image
                    // comparison instead of claiming equality.
                    return Err(format!(
                        "{format}: {path} is larger than the {MAX_STORED_FILE_BYTES} byte semantic-diff limit"
                    ));
                }
            }
            BackhandInnerNode::Symlink { link } => {
                entry.insert("type".to_string(), Value::String("symlink".to_string()));
                entry.insert(
                    "target".to_string(),
                    Value::String(link.to_string_lossy().into_owned()),
                );
            }
            BackhandInnerNode::Dir => {
                entry.insert("type".to_string(), Value::String("dir".to_string()));
            }
            BackhandInnerNode::CharacterDevice { device_number } => {
                entry.insert("type".to_string(), Value::String("char-device".to_string()));
                entry.insert("device".to_string(), json!(device_number));
            }
            BackhandInnerNode::BlockDevice { device_number } => {
                entry.insert(
                    "type".to_string(),
                    Value::String("block-device".to_string()),
                );
                entry.insert("device".to_string(), json!(device_number));
            }
            BackhandInnerNode::NamedPipe => {
                entry.insert("type".to_string(), Value::String("fifo".to_string()));
            }
            BackhandInnerNode::Socket => {
                entry.insert("type".to_string(), Value::String("socket".to_string()));
            }
        }
        entries.push((path, Value::Object(entry)));
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(json!({
        "format": format,
        "image_offset": offset,
        "snap_meta": snap_meta,
        "entries": entries.into_iter().map(|(_, value)| value).collect::<Vec<_>>(),
    }))
}

pub fn parse_flatpak(bytes: &[u8]) -> Result<Value, String> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        if looks_like_flatpak_ini(text) {
            return Ok(json!({
                "format": "flatpak",
                "kind": "reference",
                "ini": parse_ini_value(text),
                "sha256": hex(&Sha256::digest(bytes)),
                "size": bytes.len(),
            }));
        }
    }
    let scan = scan_flatpak_strings(bytes)?;
    Ok(json!({
        "format": "flatpak",
        "kind": "bundle",
        "refs": scan.refs.into_iter().collect::<Vec<_>>(),
        "commits": scan.commits.into_iter().collect::<Vec<_>>(),
        "metadata": scan.metadata.into_iter().collect::<Vec<_>>(),
        "metadata_fields": Value::Object(scan.metadata_fields),
        "strings": scan.strings,
        "sha256": hex(&Sha256::digest(bytes)),
        "size": bytes.len(),
    }))
}

fn looks_like_flatpak_ini(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with(';') && !line.starts_with('#'))
        .is_some_and(|line| line.starts_with('['))
}

struct FlatpakScan {
    strings: Vec<String>,
    refs: BTreeSet<String>,
    commits: BTreeSet<String>,
    metadata: BTreeSet<String>,
    metadata_fields: Map<String, Value>,
}

impl FlatpakScan {
    fn record(&mut self, text: &str) -> Result<(), String> {
        if self.strings.len() < MAX_FLATPAK_STRINGS {
            self.strings.push(text.to_string());
        }
        let ref_candidate = text.strip_prefix("ref=").unwrap_or(text);
        if is_flatpak_ref(ref_candidate) {
            if !self.refs.contains(ref_candidate) && self.refs.len() >= MAX_FLATPAK_MATCHES {
                return Err(format!(
                    "flatpak: more than {MAX_FLATPAK_MATCHES} refs found"
                ));
            }
            self.refs.insert(ref_candidate.to_string());
        }
        let commit_candidate = text.strip_prefix("commit=").unwrap_or(text);
        if commit_candidate.len() == 64
            && commit_candidate
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            let commit = commit_candidate.to_ascii_lowercase();
            if !self.commits.contains(&commit) && self.commits.len() >= MAX_FLATPAK_MATCHES {
                return Err(format!(
                    "flatpak: more than {MAX_FLATPAK_MATCHES} commits found"
                ));
            }
            self.commits.insert(commit);
        }
        if let Some(payload) = text.strip_prefix("metadata=") {
            self.insert_metadata_string(text)?;
            for part in payload.split(';') {
                if let Some((key, value)) = split_metadata_field(part) {
                    self.insert_metadata_field(key, value)?;
                }
            }
        } else if !text.starts_with("ref=")
            && !text.starts_with("commit=")
            && let Some((key, value)) = text.split_once('=')
        {
            let key = key.trim();
            if FLATPAK_METADATA_KEYS.contains(&key) {
                self.insert_metadata_string(text)?;
                self.insert_metadata_field(key, value.trim())?;
            }
        } else if is_flatpak_metadata_section(text) {
            self.insert_metadata_string(text)?;
        }
        Ok(())
    }

    fn insert_metadata_string(&mut self, text: &str) -> Result<(), String> {
        if !self.metadata.contains(text) && self.metadata.len() >= MAX_FLATPAK_MATCHES {
            return Err(format!(
                "flatpak: more than {MAX_FLATPAK_MATCHES} metadata entries found"
            ));
        }
        self.metadata.insert(text.to_string());
        Ok(())
    }

    fn insert_metadata_field(&mut self, key: &str, value: &str) -> Result<(), String> {
        let key = key.trim();
        let value = value.trim();
        if key.is_empty()
            || value.is_empty()
            || key.len() > 64
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        {
            return Ok(());
        }
        if !self.metadata_fields.contains_key(key)
            && self.metadata_fields.len() >= MAX_FLATPAK_METADATA_FIELDS
        {
            return Err(format!(
                "flatpak: more than {MAX_FLATPAK_METADATA_FIELDS} metadata fields found"
            ));
        }
        self.metadata_fields
            .insert(key.to_string(), Value::String(value.to_string()));
        Ok(())
    }
}

fn is_flatpak_ref(value: &str) -> bool {
    let mut parts = value.split('/');
    let Some(kind) = parts.next() else {
        return false;
    };
    if kind != "app" && kind != "runtime" {
        return false;
    }
    let (Some(id), Some(arch), Some(branch), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    [id, arch, branch].iter().all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    })
}

fn split_metadata_field(part: &str) -> Option<(&str, &str)> {
    let colon = part.find(':');
    let equals = part.find('=');
    let index = match (colon, equals) {
        (Some(colon), Some(equals)) => colon.min(equals),
        (Some(index), None) | (None, Some(index)) => index,
        (None, None) => return None,
    };
    Some((&part[..index], &part[index + 1..]))
}

fn is_flatpak_metadata_section(text: &str) -> bool {
    matches!(
        text,
        "[Application]" | "[Runtime]" | "[Extension]" | "[ExtensionOf]" | "[Environment]"
    ) || (text.starts_with("[Extension ") && text.ends_with(']'))
}

fn scan_flatpak_strings(bytes: &[u8]) -> Result<FlatpakScan, String> {
    let mut scan = FlatpakScan {
        strings: Vec::new(),
        refs: BTreeSet::new(),
        commits: BTreeSet::new(),
        metadata: BTreeSet::new(),
        metadata_fields: Map::new(),
    };
    let mut start = None;
    for (index, byte) in bytes.iter().copied().enumerate() {
        if (0x20..=0x7e).contains(&byte) {
            start.get_or_insert(index);
        } else if let Some(begin) = start.take() {
            record_flatpak_run(&mut scan, &bytes[begin..index])?;
        }
    }
    if let Some(begin) = start {
        record_flatpak_run(&mut scan, &bytes[begin..])?;
    }
    Ok(scan)
}

fn record_flatpak_run(scan: &mut FlatpakScan, run: &[u8]) -> Result<(), String> {
    if run.len() < 4 {
        return Ok(());
    }
    let bounded = &run[..run.len().min(MAX_FLATPAK_STRING_BYTES)];
    let text = String::from_utf8_lossy(bounded);
    scan.record(&text)
}

pub fn parse_msix(bytes: &[u8]) -> Result<Value, String> {
    let files = unzip(bytes)?;
    let manifest = files
        .get("AppxManifest.xml")
        .ok_or_else(|| "msix: missing AppxManifest.xml".to_string())?;
    let manifest = structured::parse_structured(FileKind::Xml, manifest)?;
    let block_map = files
        .get("AppxBlockMap.xml")
        .map(|data| structured::parse_structured(FileKind::Xml, data))
        .transpose()?;
    let content_types = files
        .get("[Content_Types].xml")
        .map(|data| structured::parse_structured(FileKind::Xml, data))
        .transpose()?;
    Ok(json!({
        "format": "msix",
        "manifest": manifest,
        "block_map": block_map,
        "content_types": content_types,
        "entries": entry_inventory(&files),
    }))
}

pub fn parse_aab(bytes: &[u8]) -> Result<Value, String> {
    let files = unzip(bytes)?;
    let bundle_config = files
        .get("BundleConfig.pb")
        .map(|data| serialization::parse_protobuf(data))
        .transpose()?;
    let mut manifests = Map::new();
    for (name, data) in &files {
        if name.ends_with("manifest/AndroidManifest.xml") {
            manifests.insert(
                name.clone(),
                serialization::parse_protobuf(data)
                    .unwrap_or_else(|error| json!({"$parse_error": error, "size": data.len()})),
            );
        }
    }
    Ok(json!({
        "format": "aab",
        "bundle_config": bundle_config,
        "manifests": manifests,
        "entries": entry_inventory(&files),
    }))
}

pub fn parse_ext4(bytes: &[u8]) -> Result<Value, String> {
    let result = catch_unwind(AssertUnwindSafe(
        || -> Result<Vec<(String, Value)>, String> {
            let mut file =
                tempfile::tempfile().map_err(|error| format!("ext4 temp file: {error}"))?;
            file.write_all(bytes)
                .map_err(|error| format!("ext4 temp write: {error}"))?;
            file.flush()
                .map_err(|error| format!("ext4 temp flush: {error}"))?;
            let options = ext4::Options {
                checksums: ext4::Checksums::Enabled,
            };
            let volume = ext4::SuperBlock::new_with_options(file, &options)
                .map_err(|error| format!("ext4 superblock: {error}"))?;
            let root = volume
                .root()
                .map_err(|error| format!("ext4 root: {error}"))?;
            let root_inode = root.number;
            let mut entries: Vec<(String, Value)> = Vec::new();
            let mut stack = vec![("/".to_string(), root, 0usize)];
            let mut visited_directories = BTreeSet::new();
            visited_directories.insert(root_inode);
            while let Some((path, inode, depth)) = stack.pop() {
                if entries.len() >= MAX_PACKAGE_ENTRIES {
                    return Err(format!(
                        "ext4: entry count exceeds the {MAX_PACKAGE_ENTRIES} entry limit"
                    ));
                }
                match inode.stat.extracted_type {
                    ext4::FileType::Directory if inode.stat.size > MAX_EXT4_DIR_BYTES => {
                        return Err(format!(
                            "ext4: {path} directory size {} exceeds the {MAX_EXT4_DIR_BYTES} byte limit",
                            inode.stat.size
                        ));
                    }
                    ext4::FileType::SymbolicLink if inode.stat.size > MAX_EXT4_SYMLINK_BYTES => {
                        return Err(format!(
                            "ext4: {path} symlink target size {} exceeds the {MAX_EXT4_SYMLINK_BYTES} byte limit",
                            inode.stat.size
                        ));
                    }
                    _ => {}
                }
                let enhanced = volume
                    .enhance(&inode)
                    .map_err(|error| format!("ext4 enhance {path}: {error}"))?;
                let mut entry = Map::new();
                entry.insert(
                    "mode".to_string(),
                    Value::String(format!("{:04o}", inode.stat.file_mode & 0o7777)),
                );
                entry.insert("uid".to_string(), json!(inode.stat.uid));
                entry.insert("gid".to_string(), json!(inode.stat.gid));
                entry.insert("size".to_string(), json!(inode.stat.size));
                entry.insert("mtime".to_string(), json!(inode.stat.mtime.epoch_secs));
                if !inode.stat.xattrs.is_empty() {
                    if inode.stat.xattrs.len() > MAX_EXT4_XATTRS {
                        return Err(format!(
                            "ext4: {path} has more than {MAX_EXT4_XATTRS} extended attributes"
                        ));
                    }
                    let mut names = inode.stat.xattrs.keys().collect::<Vec<_>>();
                    names.sort();
                    let mut total = 0usize;
                    let mut xattrs = Map::new();
                    for name in names {
                        let value = &inode.stat.xattrs[name];
                        total = total.saturating_add(name.len()).saturating_add(value.len());
                        if total > MAX_EXT4_XATTR_BYTES {
                            return Err(format!(
                                "ext4: {path} extended attributes exceed the {MAX_EXT4_XATTR_BYTES} byte limit"
                            ));
                        }
                        xattrs.insert(name.clone(), Value::String(hex(value)));
                    }
                    entry.insert("xattrs".to_string(), Value::Object(xattrs));
                }
                let kind = match &enhanced {
                    ext4::Enhanced::RegularFile => "file",
                    ext4::Enhanced::SymbolicLink(target) => {
                        entry.insert("target".to_string(), Value::String(target.clone()));
                        "symlink"
                    }
                    ext4::Enhanced::CharacterDevice(major, minor) => {
                        entry.insert("device".to_string(), json!([major, minor]));
                        "char-device"
                    }
                    ext4::Enhanced::BlockDevice(major, minor) => {
                        entry.insert("device".to_string(), json!([major, minor]));
                        "block-device"
                    }
                    ext4::Enhanced::Directory(_) => "dir",
                    ext4::Enhanced::Fifo => "fifo",
                    ext4::Enhanced::Socket => "socket",
                };
                entry.insert("type".to_string(), Value::String(kind.to_string()));
                if kind == "file" {
                    if inode.stat.size > MAX_STORED_FILE_BYTES as u64 {
                        return Err(format!(
                            "ext4: {path} is larger than the {MAX_STORED_FILE_BYTES} byte semantic-diff limit"
                        ));
                    }
                    let mut data = Vec::new();
                    let reader = volume
                        .open(&inode)
                        .map_err(|error| format!("ext4 read {path}: {error}"))?;
                    let mut limited = reader.take(MAX_STORED_FILE_BYTES as u64 + 1);
                    limited
                        .read_to_end(&mut data)
                        .map_err(|error| format!("ext4 read {path}: {error}"))?;
                    if data.len() > MAX_STORED_FILE_BYTES {
                        return Err(format!(
                            "ext4: {path} exceeds the {MAX_STORED_FILE_BYTES} byte semantic-diff limit"
                        ));
                    }
                    entry.insert("actual_size".to_string(), json!(data.len()));
                    entry.insert(
                        "sha256".to_string(),
                        Value::String(hex(&Sha256::digest(&data))),
                    );
                    if let Some(text) = text_payload(&data) {
                        entry.insert("text".to_string(), Value::String(text));
                    }
                }
                entries.push((path.clone(), Value::Object(entry)));
                if let ext4::Enhanced::Directory(children) = &enhanced {
                    if depth >= MAX_EXT4_DEPTH {
                        return Err(format!(
                            "ext4: directory nesting exceeds {MAX_EXT4_DEPTH} levels at {path}"
                        ));
                    }
                    for child in children.iter().rev() {
                        if child.name == "." || child.name == ".." {
                            continue;
                        }
                        if child.name.contains('/') || child.name.contains('\0') {
                            return Err(format!("ext4: invalid directory entry name at {path}"));
                        }
                        let child_path = format!("{path}/{}", child.name);
                        if entries.len() + stack.len() >= MAX_PACKAGE_ENTRIES {
                            return Err(format!(
                                "ext4: entry count exceeds the {MAX_PACKAGE_ENTRIES} entry limit"
                            ));
                        }
                        let child_inode = volume
                            .load_inode(child.inode)
                            .map_err(|error| format!("ext4 load {child_path}: {error}"))?;
                        if matches!(child_inode.stat.extracted_type, ext4::FileType::Directory)
                            && !visited_directories.insert(child.inode)
                        {
                            return Err(format!(
                                "ext4: directory cycle or repeated directory inode {} at {child_path}",
                                child.inode
                            ));
                        }
                        stack.push((child_path, child_inode, depth + 1));
                    }
                }
            }
            Ok(entries)
        },
    ));
    match result {
        Ok(Ok(mut entries)) => {
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            Ok(json!({
                "format": "ext4",
                "entries": entries.into_iter().map(|(_, value)| value).collect::<Vec<_>>(),
                "file_size": bytes.len(),
                "sha256": hex(&Sha256::digest(bytes)),
            }))
        }
        Ok(Err(error)) => Err(error),
        Err(_) => Err("ext4: parser panicked on this image".to_string()),
    }
}

pub fn parse_dmg(bytes: &[u8]) -> Result<Value, String> {
    match catch_unwind(AssertUnwindSafe(|| parse_dmg_inner(bytes))) {
        Ok(result) => result,
        Err(_) => Err("dmg: parser panicked on this image".to_string()),
    }
}

fn parse_dmg_inner(bytes: &[u8]) -> Result<Value, String> {
    let mut temp = tempfile::Builder::new()
        .suffix(".dmg")
        .tempfile()
        .map_err(|error| format!("dmg temp file: {error}"))?;
    temp.write_all(bytes)
        .map_err(|error| format!("dmg temp write: {error}"))?;
    temp.flush()
        .map_err(|error| format!("dmg temp flush: {error}"))?;
    let path = temp.path();
    let mut file = std::fs::File::open(path).map_err(|error| format!("dmg open: {error}"))?;
    let koly = udif::KolyHeader::read(&mut file).map_err(|error| format!("dmg koly: {error}"))?;
    // Koly offsets and lengths are attacker-controlled. `udif` allocates
    // buffers from them and expands `mish` block-run vectors from an unchecked
    // count, so validate every range before handing the file to it.
    let file_len = bytes.len() as u64;
    checked_dmg_range(
        "data fork",
        koly.data_fork_offset,
        koly.data_fork_length,
        file_len,
    )?;
    checked_dmg_range(
        "resource fork",
        koly.rsrc_fork_offset,
        koly.rsrc_fork_length,
        file_len,
    )?;
    checked_dmg_range("plist", koly.plist_offset, koly.plist_length, file_len)?;
    if koly.plist_length > MAX_DMG_PLIST_BYTES {
        return Err(format!(
            "dmg plist length {} exceeds the {MAX_DMG_PLIST_BYTES} byte limit",
            koly.plist_length
        ));
    }
    let plist = if koly.plist_length == 0 {
        None
    } else {
        let start = usize::try_from(koly.plist_offset)
            .map_err(|_| "dmg plist offset does not fit in memory".to_string())?;
        let length = usize::try_from(koly.plist_length)
            .map_err(|_| "dmg plist length does not fit in memory".to_string())?;
        let end = start
            .checked_add(length)
            .ok_or_else(|| "dmg plist range overflow".to_string())?;
        let data = bytes
            .get(start..end)
            .ok_or_else(|| "dmg plist range exceeds the image".to_string())?;
        let value = plist::from_bytes::<plist::Value>(data)
            .map_err(|error| format!("dmg plist: {error}"))?;
        validate_dmg_plist(&value, koly.data_fork_length)?;
        Some(value)
    };
    let archive = udif::DmgArchive::open(path).map_err(|error| format!("dmg open: {error}"))?;
    let stats = archive.stats();
    let compression = archive.compression_info();
    let partitions: Vec<Value> = archive
        .partitions()
        .into_iter()
        .map(|partition| {
            json!({
                "name": partition.name,
                "id": partition.id,
                "sectors": partition.sectors,
                "size": partition.size,
                "compressed_size": partition.compressed_size,
                "partition_type": format!("{:?}", partition.partition_type),
            })
        })
        .collect();
    let block_maps = dmg_block_maps(plist.as_ref())?;
    Ok(json!({
        "format": "dmg",
        "koly": {
            "version": koly.version,
            "header_size": koly.header_size,
            "flags": koly.flags,
            "sector_count": koly.sector_count,
            "data_fork_offset": koly.data_fork_offset,
            "data_fork_length": koly.data_fork_length,
            "rsrc_fork_offset": koly.rsrc_fork_offset,
            "rsrc_fork_length": koly.rsrc_fork_length,
            "plist_offset": koly.plist_offset,
            "plist_length": koly.plist_length,
            "data_checksum": hex(&koly.data_checksum[..usize::try_from(koly.data_checksum_size).unwrap_or(0).min(128)]),
            "master_checksum": hex(&koly.master_checksum[..usize::try_from(koly.master_checksum_size).unwrap_or(0).min(128)]),
        },
        "stats": {
            "version": stats.version,
            "sector_count": stats.sector_count,
            "partition_count": stats.partition_count,
            "total_uncompressed": stats.total_uncompressed,
            "total_compressed": stats.total_compressed,
            "data_fork_length": stats.data_fork_length,
        },
        "compression": {
            "zero_fill_blocks": compression.zero_fill_blocks,
            "raw_blocks": compression.raw_blocks,
            "zlib_blocks": compression.zlib_blocks,
            "bzip2_blocks": compression.bzip2_blocks,
            "lzfse_blocks": compression.lzfse_blocks,
            "xz_blocks": compression.xz_blocks,
            "adc_blocks": compression.adc_blocks,
        },
        "partitions": partitions,
        "block_maps": block_maps,
        "sha256": hex(&Sha256::digest(bytes)),
        "size": bytes.len(),
    }))
}

fn checked_dmg_range(label: &str, offset: u64, length: u64, file_len: u64) -> Result<(), String> {
    let end = offset
        .checked_add(length)
        .ok_or_else(|| format!("dmg {label} range overflows"))?;
    if end > file_len {
        return Err(format!(
            "dmg {label} range {offset}..{end} exceeds the {file_len} byte image"
        ));
    }
    Ok(())
}

fn validate_dmg_plist(plist: &plist::Value, data_fork_length: u64) -> Result<(), String> {
    let Some(resource_fork) = plist
        .as_dictionary()
        .and_then(|dict| dict.get("resource-fork"))
        .and_then(plist::Value::as_dictionary)
    else {
        return Ok(());
    };
    let Some(blkx) = resource_fork.get("blkx").and_then(plist::Value::as_array) else {
        return Ok(());
    };
    if blkx.len() > MAX_DMG_BLOCK_MAPS {
        return Err(format!(
            "dmg block map count {} exceeds the {MAX_DMG_BLOCK_MAPS} limit",
            blkx.len()
        ));
    }
    for entry in blkx {
        let Some(dict) = entry.as_dictionary() else {
            continue;
        };
        let Some(data) = dict.get("Data").and_then(plist::Value::as_data) else {
            continue;
        };
        validate_dmg_mish(data, data_fork_length)?;
    }
    Ok(())
}

fn validate_dmg_mish(data: &[u8], data_fork_length: u64) -> Result<(), String> {
    if data.len() < 204 {
        return Err("dmg block map: mish header is truncated".to_string());
    }
    if &data[..4] != b"mish" {
        return Err("dmg block map: invalid mish magic".to_string());
    }
    let count = u32::from_be_bytes([data[200], data[201], data[202], data[203]]) as usize;
    let runs_bytes = count
        .checked_mul(40)
        .ok_or_else(|| "dmg block map: block run count overflow".to_string())?;
    let required = 204usize
        .checked_add(runs_bytes)
        .ok_or_else(|| "dmg block map: block run size overflow".to_string())?;
    if required > data.len() {
        return Err(format!(
            "dmg block map: {count} block runs require {required} bytes but only {} are present",
            data.len()
        ));
    }
    for index in 0..count {
        let start = 204 + index * 40;
        let run = &data[start..start + 40];
        let block_type = u32::from_be_bytes([run[0], run[1], run[2], run[3]]);
        if !matches!(
            block_type,
            0 | 1 | 2 | 0x7fff_fffe | 0xffff_ffff | 0x8000_0004..=0x8000_0008
        ) {
            return Err(format!(
                "dmg block map: unsupported block type 0x{block_type:08x}"
            ));
        }
        let compressed_offset = u64::from_be_bytes([
            run[24], run[25], run[26], run[27], run[28], run[29], run[30], run[31],
        ]);
        let compressed_length = u64::from_be_bytes([
            run[32], run[33], run[34], run[35], run[36], run[37], run[38], run[39],
        ]);
        if compressed_length > 0 {
            let end = compressed_offset
                .checked_add(compressed_length)
                .ok_or_else(|| "dmg block map: compressed range overflow".to_string())?;
            if end > data_fork_length {
                return Err(format!(
                    "dmg block map: compressed range {compressed_offset}..{end} exceeds the {data_fork_length} byte data fork"
                ));
            }
        }
    }
    Ok(())
}

fn dmg_block_maps(plist: Option<&plist::Value>) -> Result<Vec<Value>, String> {
    let Some(plist) = plist else {
        return Ok(Vec::new());
    };
    let Some(resource_fork) = plist
        .as_dictionary()
        .and_then(|dict| dict.get("resource-fork"))
        .and_then(plist::Value::as_dictionary)
    else {
        return Ok(Vec::new());
    };
    let Some(blkx) = resource_fork.get("blkx").and_then(plist::Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut maps = Vec::new();
    for entry in blkx {
        let Some(dict) = entry.as_dictionary() else {
            continue;
        };
        let name = dict
            .get("Name")
            .and_then(plist::Value::as_string)
            .unwrap_or("block-map")
            .to_string();
        let Some(data) = dict.get("Data").and_then(plist::Value::as_data) else {
            continue;
        };
        let mish = udif::MishHeader::from_bytes(data)
            .map_err(|error| format!("dmg block map: {error}"))?;
        let runs: Vec<Value> = mish
            .block_runs
            .iter()
            .map(|run| {
                json!({
                    "type": format!("{:?}", run.block_type),
                    "comment": run.comment,
                    "sector": run.sector_number,
                    "sectors": run.sector_count,
                    "compressed_offset": run.compressed_offset,
                    "compressed_length": run.compressed_length,
                })
            })
            .collect();
        maps.push(json!({
            "name": name,
            "first_sector": mish.first_sector,
            "sectors": mish.sector_count,
            "data_offset": mish.data_offset,
            "block_descriptor_count": mish.block_descriptor_count,
            "block_count": mish.actual_block_count,
            "checksum_type": mish.checksum_type,
            "checksum_size": mish.checksum_size,
            "checksum": hex(&mish.checksum[..usize::try_from(mish.checksum_size).unwrap_or(0).min(128)]),
            "block_runs": runs,
        }));
    }
    Ok(maps)
}

fn text_payload(data: &[u8]) -> Option<String> {
    if data.len() > MAX_TEXT_BYTES || data.contains(&0) {
        return None;
    }
    std::str::from_utf8(data).ok().map(str::to_string)
}

fn parse_ini_value(text: &str) -> Value {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut root = Map::new();
    let mut current: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let name = line[1..line.len() - 1].trim().to_string();
            root.entry(name.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            current = Some(name);
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            let value = Value::String(value.trim().to_string());
            match current.as_deref() {
                Some(section) => {
                    if let Some(Value::Object(object)) = root.get_mut(section) {
                        object.insert(key.to_string(), value);
                    }
                }
                None => {
                    root.insert(key.to_string(), value);
                }
            }
        }
    }
    Value::Object(root)
}

#[cfg(test)]
#[path = "../../tests/unit/diff/packages.rs"]
mod tests;
