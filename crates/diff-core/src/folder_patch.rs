use crate::error::{DiffError, Result};
use crate::folder_merge::prepare_output;
use crate::patch::{apply_patch, create_patch};
use crate::sync::{build_excludes, collect_files, files_equal};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;

const PATCH_FORMAT: &str = "diff-everything-folder-patch";
const PATCH_VERSION: u32 = 1;
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PATCH_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PATCH_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize)]
pub struct FolderPatchStats {
    pub added: usize,
    pub modified: usize,
    pub deleted: usize,
    pub unchanged: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct FolderPatchApplyStats {
    pub copied: usize,
    pub added: usize,
    pub modified: usize,
    pub deleted: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct FolderPatchManifest {
    format: String,
    version: u32,
    operations: Vec<FolderPatchOperation>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum FolderPatchOperation {
    Add {
        path: String,
        entry: String,
    },
    Modify {
        path: String,
        entry: String,
        source_size: u64,
        source_hash: u64,
    },
    Delete {
        path: String,
    },
}

/// Create a directory-level patch container. Modified files are stored as
/// bsdiff patches; added files are stored whole; deleted files are recorded
/// only by path.
pub fn create_folder_patch(
    left: &Path,
    right: &Path,
    patch_path: &Path,
    excludes: &[String],
    max_entries: usize,
) -> Result<FolderPatchStats> {
    let left = canonical_dir(left, "left")?;
    let right = canonical_dir(right, "right")?;
    let excludes = build_excludes(excludes)?;
    let left_files = collect_files(&left, &excludes, max_entries)?;
    let right_files = collect_files(&right, &excludes, max_entries)?;
    let keys: BTreeSet<String> = left_files
        .keys()
        .chain(right_files.keys())
        .cloned()
        .collect();

    let mut stats = FolderPatchStats::default();
    let mut operations = Vec::new();
    let mut payloads: Vec<(String, Vec<u8>)> = Vec::new();
    for key in keys {
        match (left_files.get(&key), right_files.get(&key)) {
            (Some(left_path), Some(right_path)) => {
                if files_equal(left_path, right_path)? {
                    stats.unchanged += 1;
                    continue;
                }
                let old = fs::read(left_path)?;
                let new = fs::read(right_path)?;
                let entry = format!("patches/{}.bsdiff", payloads.len());
                payloads.push((entry.clone(), create_patch(&old, &new)?));
                operations.push(FolderPatchOperation::Modify {
                    path: key,
                    entry,
                    source_size: old.len() as u64,
                    source_hash: content_hash(&old),
                });
                stats.modified += 1;
            }
            (Some(_), None) => {
                operations.push(FolderPatchOperation::Delete { path: key });
                stats.deleted += 1;
            }
            (None, Some(right_path)) => {
                let data = fs::read(right_path)?;
                let entry = format!("files/{}.bin", payloads.len());
                payloads.push((entry.clone(), data));
                operations.push(FolderPatchOperation::Add { path: key, entry });
                stats.added += 1;
            }
            (None, None) => {}
        }
    }
    // Deletions run before additions/modifications so a directory can be
    // replaced by a file (or vice versa) in the same patch.
    operations.sort_by_key(|operation| match operation {
        FolderPatchOperation::Delete { .. } => 0,
        _ => 1,
    });

    let manifest = FolderPatchManifest {
        format: PATCH_FORMAT.to_string(),
        version: PATCH_VERSION,
        operations,
    };
    let file = fs::File::create(patch_path)?;
    let mut writer = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    writer
        .start_file("manifest.json", options)
        .map_err(|error| DiffError::Invalid(format!("folder patch: {error}")))?;
    writer
        .write_all(
            &serde_json::to_vec_pretty(&manifest)
                .map_err(|error| DiffError::Invalid(format!("folder patch manifest: {error}")))?,
        )
        .map_err(DiffError::Io)?;
    for (entry, data) in payloads {
        writer
            .start_file(&entry, options)
            .map_err(|error| DiffError::Invalid(format!("folder patch: {error}")))?;
        writer.write_all(&data).map_err(DiffError::Io)?;
    }
    writer
        .finish()
        .map_err(|error| DiffError::Invalid(format!("folder patch: {error}")))?;
    Ok(stats)
}

/// Apply a directory patch to `source`, writing a complete result tree to
/// `output` (which must be empty or absent). The source directory is not
/// modified.
pub fn apply_folder_patch(
    source: &Path,
    patch_path: &Path,
    output: &Path,
    max_entries: usize,
) -> Result<FolderPatchApplyStats> {
    let source = canonical_dir(source, "source")?;
    let output_target = validate_output_target(output, &source)?;
    let output_preexisted = output_target.exists();

    let file = fs::File::open(patch_path)?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|error| DiffError::Invalid(format!("folder patch: {error}")))?;
    let manifest: FolderPatchManifest = {
        let mut entry = archive
            .by_name("manifest.json")
            .map_err(|error| DiffError::Invalid(format!("folder patch manifest: {error}")))?;
        let mut data = Vec::new();
        (&mut entry)
            .take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut data)
            .map_err(DiffError::Io)?;
        if data.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(DiffError::Invalid(format!(
                "folder patch manifest exceeds {MAX_MANIFEST_BYTES} bytes"
            )));
        }
        serde_json::from_slice(&data)
            .map_err(|error| DiffError::Invalid(format!("folder patch manifest: {error}")))?
    };
    if manifest.format != PATCH_FORMAT || manifest.version != PATCH_VERSION {
        return Err(DiffError::Invalid(format!(
            "unsupported folder patch format {} v{}",
            manifest.format, manifest.version
        )));
    }
    if manifest.operations.len() > max_entries {
        return Err(DiffError::Invalid(format!(
            "folder patch has more than {max_entries} operations"
        )));
    }

    let excludes = build_excludes(&[])?;
    let source_files = collect_files(&source, &excludes, max_entries)?;
    validate_folder_operations(&source_files, &manifest.operations)?;

    let output = prepare_output(&output_target)?;
    if output == source || output.starts_with(&source) {
        if !output_preexisted {
            let _ = fs::remove_dir(&output);
        }
        return Err(DiffError::Invalid(
            "patch output must not be inside the source directory".to_string(),
        ));
    }
    let staging_parent = output.parent().ok_or_else(|| {
        DiffError::Invalid("folder patch output has no parent directory".to_string())
    })?;
    let staging = tempfile::Builder::new()
        .prefix(".diff-everything-folder-patch-")
        .tempdir_in(staging_parent)
        .map_err(DiffError::Io)?;
    let staging_path = staging.path().to_path_buf();
    let result = apply_folder_patch_inner(
        &source,
        &source_files,
        manifest,
        &mut archive,
        staging.path(),
    );
    let stats = match result {
        Ok(stats) => stats,
        Err(error) => {
            if !output_preexisted {
                let _ = fs::remove_dir(&output);
            }
            return Err(error);
        }
    };
    fs::remove_dir(&output).map_err(DiffError::Io)?;
    if let Err(error) = fs::rename(&staging_path, &output) {
        let _ = fs::create_dir(&output);
        return Err(DiffError::Io(error));
    }
    std::mem::forget(staging);
    Ok(stats)
}

fn apply_folder_patch_inner(
    source: &Path,
    source_files: &std::collections::BTreeMap<String, PathBuf>,
    manifest: FolderPatchManifest,
    archive: &mut zip::ZipArchive<BufReader<fs::File>>,
    staging: &Path,
) -> Result<FolderPatchApplyStats> {
    let mut stats = FolderPatchApplyStats::default();
    let mut expanded = 0u64;
    for (relative, path) in source_files {
        let destination = staging.join(relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(path, &destination)?;
        stats.copied += 1;
    }

    for operation in manifest.operations {
        match operation {
            FolderPatchOperation::Delete { path } => {
                let destination = staging.join(&path);
                if destination.is_file() {
                    fs::remove_file(&destination)?;
                    prune_empty_parents(staging, &destination);
                    stats.deleted += 1;
                }
            }
            FolderPatchOperation::Add { path, entry } => {
                let data = read_archive_entry(archive, &entry)?;
                expanded = expanded.saturating_add(data.len() as u64);
                if expanded > MAX_PATCH_TOTAL_BYTES {
                    return Err(DiffError::Invalid(format!(
                        "folder patch expands beyond {MAX_PATCH_TOTAL_BYTES} bytes"
                    )));
                }
                write_output_file(staging, &path, &data)?;
                stats.added += 1;
            }
            FolderPatchOperation::Modify {
                path,
                entry,
                source_size,
                source_hash,
            } => {
                let source_file = source_files.get(&path).ok_or_else(|| {
                    DiffError::Invalid(format!(
                        "patch source {} is missing or not a regular file",
                        source.join(&path).display()
                    ))
                })?;
                let old = fs::read(source_file).map_err(|error| {
                    DiffError::Invalid(format!(
                        "patch source {} is missing: {error}",
                        source_file.display()
                    ))
                })?;
                if old.len() as u64 != source_size || content_hash(&old) != source_hash {
                    return Err(DiffError::Invalid(format!(
                        "patch source {} does not match the recorded base",
                        source_file.display()
                    )));
                }
                let patch = read_archive_entry(archive, &entry)?;
                expanded = expanded.saturating_add(patch.len() as u64);
                if expanded > MAX_PATCH_TOTAL_BYTES {
                    return Err(DiffError::Invalid(format!(
                        "folder patch expands beyond {MAX_PATCH_TOTAL_BYTES} bytes"
                    )));
                }
                let new = apply_patch(&old, &patch)?;
                expanded = expanded.saturating_add(new.len() as u64);
                if expanded > MAX_PATCH_TOTAL_BYTES {
                    return Err(DiffError::Invalid(format!(
                        "folder patch expands beyond {MAX_PATCH_TOTAL_BYTES} bytes"
                    )));
                }
                write_output_file(staging, &path, &new)?;
                stats.modified += 1;
            }
        }
    }
    Ok(stats)
}

fn validate_folder_operations(
    source_files: &std::collections::BTreeMap<String, PathBuf>,
    operations: &[FolderPatchOperation],
) -> Result<()> {
    let mut current_files: BTreeSet<String> = source_files.keys().cloned().collect();
    let mut seen_paths = BTreeSet::new();
    for operation in operations {
        match operation {
            FolderPatchOperation::Delete { path } => {
                if !safe_relative_path(path) {
                    return Err(DiffError::Invalid(format!(
                        "unsafe path in folder patch: {path}"
                    )));
                }
                if !seen_paths.insert(path.clone()) {
                    return Err(DiffError::Invalid(format!(
                        "duplicate path in folder patch: {path}"
                    )));
                }
                current_files.remove(path);
            }
            FolderPatchOperation::Add { path, entry } => {
                if !safe_relative_path(path) || !safe_archive_entry(entry) {
                    return Err(DiffError::Invalid(format!(
                        "unsafe add operation in folder patch: {path}"
                    )));
                }
                if !seen_paths.insert(path.clone()) {
                    return Err(DiffError::Invalid(format!(
                        "duplicate path in folder patch: {path}"
                    )));
                }
                validate_file_destination(path, &current_files)?;
                if current_files.contains(path) {
                    return Err(DiffError::Invalid(format!(
                        "add path already exists in patch source: {path}"
                    )));
                }
                current_files.insert(path.clone());
            }
            FolderPatchOperation::Modify {
                path,
                entry,
                source_size: _,
                source_hash: _,
            } => {
                if !safe_relative_path(path) || !safe_archive_entry(entry) {
                    return Err(DiffError::Invalid(format!(
                        "unsafe modify operation in folder patch: {path}"
                    )));
                }
                if !seen_paths.insert(path.clone()) {
                    return Err(DiffError::Invalid(format!(
                        "duplicate path in folder patch: {path}"
                    )));
                }
                validate_file_destination(path, &current_files)?;
                if !current_files.contains(path) {
                    return Err(DiffError::Invalid(format!(
                        "patch source {} is missing or not a regular file",
                        path
                    )));
                }
            }
        }
    }
    Ok(())
}

fn validate_file_destination(path: &str, current_files: &BTreeSet<String>) -> Result<()> {
    for existing in current_files {
        if existing != path
            && existing.len() > path.len()
            && existing.starts_with(path)
            && existing.as_bytes().get(path.len()) == Some(&b'/')
        {
            return Err(DiffError::Invalid(format!(
                "folder patch path conflicts with existing file: {path}"
            )));
        }
    }
    let parts: Vec<&str> = path.split('/').collect();
    let mut prefix = String::new();
    for part in &parts[..parts.len().saturating_sub(1)] {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        if current_files.contains(&prefix) {
            return Err(DiffError::Invalid(format!(
                "folder patch path conflicts with parent file: {path}"
            )));
        }
    }
    Ok(())
}

fn validate_output_target(output: &Path, source: &Path) -> Result<PathBuf> {
    match fs::symlink_metadata(output) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(DiffError::Invalid(format!(
                    "merge output must not be a symbolic link: {}",
                    output.display()
                )));
            }
            if !metadata.is_dir() {
                return Err(DiffError::Invalid(format!(
                    "merge output is not a directory: {}",
                    output.display()
                )));
            }
            if fs::read_dir(output)?.next().is_some() {
                return Err(DiffError::Invalid(format!(
                    "merge output directory must be empty: {}",
                    output.display()
                )));
            }
            let canonical = output
                .canonicalize()
                .map_err(|error| DiffError::Invalid(format!("merge output: {error}")))?;
            if canonical == source || canonical.starts_with(source) {
                return Err(DiffError::Invalid(
                    "patch output must not be inside the source directory".to_string(),
                ));
            }
            return Ok(canonical);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(DiffError::Invalid(format!(
                "merge output {}: {error}",
                output.display()
            )));
        }
    }
    let absolute = if output.is_absolute() {
        output.to_path_buf()
    } else {
        std::env::current_dir()?.join(output)
    };
    let mut tail = Vec::new();
    let mut cursor = absolute.as_path();
    loop {
        if cursor.exists() {
            let mut resolved = cursor
                .canonicalize()
                .map_err(|error| DiffError::Invalid(format!("merge output: {error}")))?;
            for component in tail.iter().rev() {
                resolved.push(component);
            }
            if resolved == source || resolved.starts_with(source) {
                return Err(DiffError::Invalid(
                    "patch output must not be inside the source directory".to_string(),
                ));
            }
            return Ok(resolved);
        }
        match (cursor.parent(), cursor.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                cursor = parent;
            }
            _ => {
                return Err(DiffError::Invalid(format!(
                    "merge output: invalid path {}",
                    output.display()
                )));
            }
        }
    }
}

fn prune_empty_parents(root: &Path, deleted: &Path) {
    let mut current = deleted.parent();
    while let Some(path) = current {
        if path == root || fs::remove_dir(path).is_err() {
            break;
        }
        current = path.parent();
    }
}

fn canonical_dir(path: &Path, label: &str) -> Result<PathBuf> {
    let canonical = path
        .canonicalize()
        .map_err(|error| DiffError::Invalid(format!("{label} directory: {error}")))?;
    if !canonical.is_dir() {
        return Err(DiffError::Invalid(format!(
            "{label} is not a directory: {}",
            path.display()
        )));
    }
    Ok(canonical)
}

fn content_hash(bytes: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn safe_relative_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.contains('\\') {
        return false;
    }
    let mut parts = path.split('/');
    let Some(first) = parts.next() else {
        return false;
    };
    // `Path::join` treats a Windows drive path such as `C:/Windows/...` as an
    // absolute path and replaces the output root. Reject drive prefixes even
    // when this code is running on a Unix host so a patch cannot escape when
    // it is moved between platforms.
    let first_bytes = first.as_bytes();
    if first_bytes.len() >= 2 && first_bytes[1] == b':' && first_bytes[0].is_ascii_alphabetic() {
        return false;
    }
    if !safe_path_component(first) || !parts.all(safe_path_component) {
        return false;
    }
    // Windows path components also carry prefixes/root markers that a plain
    // string check would miss (for example `C:relative`).
    #[cfg(windows)]
    {
        use std::path::Component;
        if std::path::Path::new(path)
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            return false;
        }
    }
    true
}

fn safe_path_component(component: &str) -> bool {
    if component.is_empty()
        || component == "."
        || component == ".."
        || component.chars().any(char::is_control)
        || component.ends_with(' ')
        || component.ends_with('.')
    {
        return false;
    }
    let stem = component.split('.').next().unwrap_or(component);
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    let bytes = upper.as_bytes();
    !(bytes.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && (b'1'..=b'9').contains(&bytes[3]))
}

fn safe_archive_entry(entry: &str) -> bool {
    safe_relative_path(entry) && (entry.starts_with("patches/") || entry.starts_with("files/"))
}

fn read_archive_entry(
    archive: &mut zip::ZipArchive<BufReader<fs::File>>,
    entry: &str,
) -> Result<Vec<u8>> {
    let mut file = archive
        .by_name(entry)
        .map_err(|error| DiffError::Invalid(format!("folder patch entry {entry}: {error}")))?;
    let mut data = Vec::new();
    file.by_ref()
        .take(MAX_PATCH_ENTRY_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(DiffError::Io)?;
    if data.len() as u64 > MAX_PATCH_ENTRY_BYTES {
        return Err(DiffError::Invalid(format!(
            "folder patch entry {entry} exceeds {MAX_PATCH_ENTRY_BYTES} bytes"
        )));
    }
    Ok(data)
}

#[cfg(test)]
#[path = "../tests/unit/folder_patch.rs"]
mod tests;

fn write_output_file(root: &Path, relative: &str, data: &[u8]) -> Result<()> {
    let destination = root.join(relative);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    if destination.is_dir() {
        return Err(DiffError::Invalid(format!(
            "folder patch path is a directory: {}",
            destination.display()
        )));
    }
    fs::write(destination, data)?;
    Ok(())
}
