use crate::error::{DiffError, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Component, Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncMode {
    LeftToRight,
    RightToLeft,
    MirrorLeftToRight,
    MirrorRightToLeft,
}

impl SyncMode {
    pub fn source_is_left(self) -> bool {
        matches!(self, Self::LeftToRight | Self::MirrorLeftToRight)
    }

    pub fn mirror(self) -> bool {
        matches!(self, Self::MirrorLeftToRight | Self::MirrorRightToLeft)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::LeftToRight => "left -> right",
            Self::RightToLeft => "right -> left",
            Self::MirrorLeftToRight => "mirror left -> right",
            Self::MirrorRightToLeft => "mirror right -> left",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SyncAction {
    Copy {
        from: PathBuf,
        to: PathBuf,
        relative: String,
    },
    Delete {
        path: PathBuf,
        relative: String,
    },
}

impl SyncAction {
    pub fn relative(&self) -> &str {
        match self {
            Self::Copy { relative, .. } | Self::Delete { relative, .. } => relative,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncPlan {
    pub left: PathBuf,
    pub right: PathBuf,
    pub mode: SyncMode,
    pub actions: Vec<SyncAction>,
}

impl SyncPlan {
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SyncStats {
    pub copied: usize,
    pub deleted: usize,
    pub backed_up: usize,
}

pub fn plan_sync(
    left: &Path,
    right: &Path,
    mode: SyncMode,
    excludes: &[String],
    max_entries: usize,
) -> Result<SyncPlan> {
    let left = left
        .canonicalize()
        .map_err(|error| DiffError::Invalid(format!("left directory: {error}")))?;
    let right = right
        .canonicalize()
        .map_err(|error| DiffError::Invalid(format!("right directory: {error}")))?;
    if left == right {
        return Err(DiffError::Invalid(
            "source and destination are the same directory".to_string(),
        ));
    }
    if !left.is_dir() || !right.is_dir() {
        return Err(DiffError::Invalid(
            "sync requires two directories".to_string(),
        ));
    }
    if left.starts_with(&right) || right.starts_with(&left) {
        return Err(DiffError::Invalid(
            "sync directories must not overlap: one directory is inside the other".to_string(),
        ));
    }

    let excludes = build_excludes(excludes)?;
    let left_files = collect_files(&left, &excludes, max_entries)?;
    let right_files = collect_files(&right, &excludes, max_entries)?;

    let (destination_root, source, destination) = if mode.source_is_left() {
        (&right, &left_files, &right_files)
    } else {
        (&left, &right_files, &left_files)
    };

    let keys: BTreeSet<String> = source.keys().chain(destination.keys()).cloned().collect();
    let mut actions = Vec::new();
    for key in keys {
        match (source.get(&key), destination.get(&key)) {
            (Some(source_path), Some(destination_path)) => {
                if !files_equal(source_path, destination_path)? {
                    actions.push(SyncAction::Copy {
                        from: source_path.clone(),
                        to: destination_path.clone(),
                        relative: key,
                    });
                }
            }
            (Some(source_path), None) => {
                let target = destination_root.join(relative_path(&key));
                actions.push(SyncAction::Copy {
                    from: source_path.clone(),
                    to: target,
                    relative: key,
                });
            }
            (None, Some(destination_path)) => {
                if mode.mirror() {
                    actions.push(SyncAction::Delete {
                        path: destination_path.clone(),
                        relative: key,
                    });
                }
            }
            (None, None) => {}
        }
    }

    for action in &actions {
        if let SyncAction::Copy { to, .. } = action {
            validate_target_path(destination_root, to, "sync destination")?;
        }
    }

    Ok(SyncPlan {
        left,
        right,
        mode,
        actions,
    })
}

pub fn apply_sync(plan: &SyncPlan, backup_dir: Option<&Path>) -> Result<SyncStats> {
    let mut stats = SyncStats::default();
    let (source_root, destination_root) = if plan.mode.source_is_left() {
        (&plan.left, &plan.right)
    } else {
        (&plan.right, &plan.left)
    };

    // Preflight every action before touching the filesystem so a malformed
    // plan or an unsafe destination/backup path cannot leave a partial sync.
    for action in &plan.actions {
        let relative = action.relative();
        if !safe_relative_path(relative) {
            return Err(DiffError::Invalid(format!(
                "sync plan contains unsafe relative path: {relative:?}"
            )));
        }
        match action {
            SyncAction::Copy { from, to, .. } => {
                validate_target_path(source_root, from, "sync source")?;
                validate_target_path(destination_root, to, "sync destination")?;
            }
            SyncAction::Delete { path, .. } => {
                validate_target_path(destination_root, path, "sync destination")?;
            }
        }
    }

    let backup_root = match backup_dir {
        Some(dir) => {
            let resolved = resolve_path(dir).map_err(|error| {
                DiffError::Invalid(format!("backup directory {}: {error}", dir.display()))
            })?;
            for (label, root) in [("left", &plan.left), ("right", &plan.right)] {
                if resolved == *root || resolved.starts_with(root) || root.starts_with(&resolved) {
                    return Err(DiffError::Invalid(format!(
                        "backup directory must not overlap the {label} sync directory: {}",
                        dir.display()
                    )));
                }
            }
            if let Ok(metadata) = fs::symlink_metadata(&resolved)
                && !metadata.is_dir()
            {
                return Err(DiffError::Invalid(format!(
                    "backup path is not a directory: {}",
                    dir.display()
                )));
            }
            for action in &plan.actions {
                let target = resolved.join(relative_path(action.relative()));
                validate_target_path(&resolved, &target, "sync backup")?;
            }
            Some(resolved)
        }
        None => None,
    };
    if let Some(backup_root) = &backup_root {
        fs::create_dir_all(backup_root)?;
    }

    for action in &plan.actions {
        match action {
            SyncAction::Delete { path, relative } => {
                if path.exists() {
                    if let Some(backup_root) = backup_root.as_deref() {
                        backup_file(path, backup_root, relative)?;
                        stats.backed_up += 1;
                    }
                    fs::remove_file(path)?;
                    stats.deleted += 1;
                }
            }
            SyncAction::Copy { from, to, relative } => {
                if let Some(parent) = to.parent() {
                    fs::create_dir_all(parent)?;
                }
                if to.exists()
                    && let Some(backup_root) = backup_root.as_deref()
                {
                    backup_file(to, backup_root, relative)?;
                    stats.backed_up += 1;
                }
                replace_with_copy(from, to)?;
                stats.copied += 1;
            }
        }
    }

    if plan.mode.mirror() {
        remove_empty_dirs(destination_root)?;
    }

    Ok(stats)
}

pub(crate) fn build_excludes(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = Glob::new(pattern).map_err(|error| {
            DiffError::Invalid(format!("invalid exclude glob {pattern:?}: {error}"))
        })?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|error| DiffError::Invalid(format!("exclude glob: {error}")))
}

pub(crate) fn collect_files(
    root: &Path,
    excludes: &GlobSet,
    max_entries: usize,
) -> Result<BTreeMap<String, PathBuf>> {
    let mut files = BTreeMap::new();
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = entry.map_err(|error| DiffError::Invalid(format!("walk error: {error}")))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(root)
            .map_err(|error| DiffError::Invalid(format!("strip prefix: {error}")))?;
        let key = relative_key(relative)?;
        if is_excluded(excludes, &key) {
            continue;
        }
        if files.len() >= max_entries {
            return Err(DiffError::Invalid(format!(
                "sync file limit exceeded (max {max_entries})"
            )));
        }
        files.insert(key, entry.path().to_path_buf());
    }
    Ok(files)
}

/// Convert a walked relative path into a portable `/`-separated key.
///
/// Deriving the key from path components (instead of replacing backslashes
/// in a lossy string) prevents a literal backslash in a Unix file name from
/// turning into a path separator or a `..` traversal component.
pub(crate) fn relative_key(relative: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(DiffError::Invalid(format!(
                "unsafe path component in relative path: {}",
                relative.display()
            )));
        };
        let text = name.to_str().ok_or_else(|| {
            DiffError::Invalid(format!(
                "file name is not valid UTF-8: {}",
                relative.display()
            ))
        })?;
        if text.contains(['/', '\\']) {
            return Err(DiffError::Invalid(format!(
                "unsupported separator character in file name: {}",
                relative.display()
            )));
        }
        parts.push(text);
    }
    if parts.is_empty() {
        return Err(DiffError::Invalid(format!(
            "empty relative path: {}",
            relative.display()
        )));
    }
    Ok(parts.join("/"))
}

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

fn relative_path(key: &str) -> PathBuf {
    PathBuf::from(key.replace('/', std::path::MAIN_SEPARATOR_STR))
}

/// Resolve an existing path through symlinks, or construct the equivalent
/// canonical path for a destination that does not exist yet without creating
/// anything on disk. This lets callers validate containment before writing.
pub(crate) fn resolve_path(path: &Path) -> std::io::Result<PathBuf> {
    enum Pending {
        Normal(OsString),
        Parent,
    }

    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut prefix = PathBuf::new();
    let mut pending = Vec::new();
    let mut missing = false;
    for component in absolute.components() {
        if missing {
            match component {
                Component::CurDir | Component::Prefix(_) | Component::RootDir => {}
                Component::ParentDir => pending.push(Pending::Parent),
                Component::Normal(name) => pending.push(Pending::Normal(name.to_os_string())),
            }
            continue;
        }
        match component {
            Component::Prefix(_) | Component::RootDir => prefix.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                prefix.pop();
            }
            Component::Normal(name) => {
                prefix.push(name);
                if !prefix.exists() {
                    prefix.pop();
                    pending.push(Pending::Normal(name.to_os_string()));
                    missing = true;
                }
            }
        }
    }
    let mut resolved = prefix.canonicalize()?;
    for component in pending {
        match component {
            Pending::Normal(name) => resolved.push(name),
            Pending::Parent => {
                resolved.pop();
            }
        }
    }
    Ok(resolved)
}

fn safe_relative_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.contains('\\') {
        return false;
    }
    let mut parts = path.split('/');
    let Some(first) = parts.next() else {
        return false;
    };
    let first_bytes = first.as_bytes();
    if first_bytes.len() >= 2 && first_bytes[1] == b':' && first_bytes[0].is_ascii_alphabetic() {
        return false;
    }
    if first.is_empty() || first == "." || first == ".." {
        return false;
    }
    if !parts.all(|part| !part.is_empty() && part != "." && part != "..") {
        return false;
    }
    #[cfg(windows)]
    {
        if Path::new(path)
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            return false;
        }
    }
    true
}

fn validate_target_path(root: &Path, path: &Path, context: &str) -> Result<()> {
    let relative = path.strip_prefix(root).map_err(|_| {
        DiffError::Invalid(format!(
            "{context} path escapes its directory: {}",
            path.display()
        ))
    })?;
    let mut current = root.to_path_buf();
    let mut has_component = false;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(DiffError::Invalid(format!(
                "{context} path escapes its directory: {}",
                path.display()
            )));
        };
        has_component = true;
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(DiffError::Invalid(format!(
                    "{context} contains a symbolic link: {}",
                    current.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                // A non-directory ancestor (for example on Unix when a path
                // component is a regular file) cannot contain a symlink.
                let blocked_by_file = current.parent().is_some_and(|parent| {
                    fs::symlink_metadata(parent)
                        .is_ok_and(|metadata| !metadata.is_dir() && !metadata.is_symlink())
                });
                if blocked_by_file {
                    break;
                }
                return Err(error.into());
            }
        }
    }
    if !has_component {
        return Err(DiffError::Invalid(format!(
            "{context} path does not name a file: {}",
            path.display()
        )));
    }
    Ok(())
}

fn backup_file(path: &Path, backup_dir: &Path, relative: &str) -> Result<()> {
    let target = backup_dir.join(relative_path(relative));
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    replace_with_copy(path, &target)?;
    Ok(())
}

/// Copy over a destination without writing through a pre-existing file.
///
/// Removing the destination first breaks hard links to unrelated files and
/// avoids truncating a file reached through a directory-entry race; the
/// preflight checks still reject symbolic links.
pub(crate) fn replace_with_copy(from: &Path, to: &Path) -> Result<()> {
    match fs::symlink_metadata(to) {
        Ok(metadata) if metadata.is_dir() => {
            return Err(DiffError::Invalid(format!(
                "destination is a directory: {}",
                to.display()
            )));
        }
        Ok(_) => {
            fs::remove_file(to)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    fs::copy(from, to)?;
    Ok(())
}

fn remove_empty_dirs(root: &Path) -> Result<()> {
    let mut directories: Vec<PathBuf> = WalkDir::new(root)
        .follow_links(false)
        .min_depth(1)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_dir())
        .map(|entry| entry.path().to_path_buf())
        .collect();
    directories.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for directory in directories {
        if directory.read_dir()?.next().is_none() {
            fs::remove_dir(&directory)?;
        }
    }
    Ok(())
}

pub(crate) fn files_equal(left: &Path, right: &Path) -> Result<bool> {
    let left_meta = fs::metadata(left)?;
    let right_meta = fs::metadata(right)?;
    if left_meta.len() != right_meta.len() {
        return Ok(false);
    }
    let mut left_reader = BufReader::new(fs::File::open(left)?);
    let mut right_reader = BufReader::new(fs::File::open(right)?);
    let mut left_buffer = [0u8; 64 * 1024];
    let mut right_buffer = [0u8; 64 * 1024];
    loop {
        let left_len = read_chunk(&mut left_reader, &mut left_buffer)?;
        let right_len = read_chunk(&mut right_reader, &mut right_buffer)?;
        if left_len != right_len {
            return Ok(false);
        }
        if left_len == 0 {
            return Ok(true);
        }
        if left_buffer[..left_len] != right_buffer[..right_len] {
            return Ok(false);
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
#[path = "../tests/unit/sync.rs"]
mod tests;
