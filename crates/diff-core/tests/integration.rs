//! Single integration-test target for diff-core.
//!
//! The individual case files live under `tests/cases/` and are compiled as
//! modules of this one test binary. Keeping one link step instead of six is a
//! large win on Windows, where each test executable links the full dependency
//! graph.

#![allow(clippy::field_reassign_with_default)]

/// Builds `DiffOptions` from a `Default` value. `DiffOptions` is
/// `#[non_exhaustive]`, so downstream crates cannot use struct-update syntax.
macro_rules! options {
    ($($field:ident $(: $value:expr)?),* $(,)?) => {{
        let mut options = diff_core::DiffOptions::default();
        $(options.$field = options!(@value $field $(: $value)?);)*
        options
    }};
    (@value $field:ident : $value:expr) => { $value };
    (@value $field:ident) => { $field };
}

#[path = "cases/ai_model_formats.rs"]
mod ai_model_formats;

#[path = "cases/bytecode_dotnet.rs"]
mod bytecode_dotnet;

#[path = "cases/columnar_stores.rs"]
mod columnar_stores;

#[path = "cases/disk_images.rs"]
mod disk_images;

#[path = "cases/engine.rs"]
mod engine;

#[path = "cases/extended_format_additions.rs"]
mod extended_format_additions;

#[path = "cases/extended_formats.rs"]
mod extended_formats;

#[path = "cases/folder_merge.rs"]
mod folder_merge;

#[path = "cases/folder_patch.rs"]
mod folder_patch;

#[path = "cases/formats.rs"]
mod formats;

#[path = "cases/media_formats.rs"]
mod media_formats;

#[path = "cases/ole_cfb_formats.rs"]
mod ole_cfb_formats;

#[path = "cases/pdb.rs"]
mod pdb;

#[path = "cases/robustness.rs"]
mod robustness;

#[path = "cases/udf_exfat_android_lp.rs"]
mod udf_exfat_android_lp;

#[path = "cases/rar_filesystems.rs"]
mod rar_filesystems;

#[path = "cases/rocksdb_sstable.rs"]
mod rocksdb_sstable;

#[path = "cases/windows_artifacts.rs"]
mod windows_artifacts;

#[path = "cases/scientific_formats.rs"]
mod scientific_formats;
#[path = "cases/xps_visio.rs"]
mod xps_visio;
