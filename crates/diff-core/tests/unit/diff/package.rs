//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use sha2::{Digest, Sha256};
use std::io::Write as _;

fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    buffer.into_inner()
}

#[test]
fn hashes_entries_without_materializing_and_reuses_the_buffer() {
    let bytes = zip_bytes(&[
        ("media/a.bin", b"first payload"),
        ("media/b.bin", b"second payload"),
    ]);
    let package = Package::new(&bytes).unwrap();

    let (first_hash, first_size) = package.hash_entry("media/a.bin").unwrap().unwrap();
    let (second_hash, second_size) = package.hash_entry("media/b.bin").unwrap().unwrap();
    assert_eq!(first_size, 13);
    assert_eq!(second_size, 14);
    let expected: String = Sha256::digest(b"first payload")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(first_hash, expected);
    assert_ne!(first_hash, second_hash);
    assert!(package.hash_entry("missing.bin").unwrap().is_none());

    // A second pass must produce the same result after the scratch buffer was
    // reused by the previous entry.
    assert_eq!(
        package.hash_entry("media/a.bin").unwrap().unwrap(),
        (first_hash, first_size)
    );
}

#[test]
fn read_and_hash_reserve_budget_before_decompressing() {
    let bytes = zip_bytes(&[("media/a.bin", b"first payload")]);
    let budget = std::sync::Arc::new(crate::engine::ResourceBudget::new(12));
    let package = Package::with_limits(&bytes, Some(budget.clone()), 1024).unwrap();

    let error = package.read("media/a.bin").unwrap_err();
    assert!(error.contains("expanded-bytes budget exhausted"), "{error}");
    assert_eq!(budget.expanded_bytes(), 0);

    let error = package.hash_entry("media/a.bin").unwrap_err();
    assert!(error.contains("expanded-bytes budget exhausted"), "{error}");
    assert_eq!(budget.expanded_bytes(), 0);
}

#[test]
fn read_and_hash_settle_reservations_to_the_actual_entry_size() {
    let bytes = zip_bytes(&[("media/a.bin", b"first payload")]);
    let budget = std::sync::Arc::new(crate::engine::ResourceBudget::new(100));
    let package = Package::with_limits(&bytes, Some(budget.clone()), 1024).unwrap();

    assert_eq!(package.read("media/a.bin").unwrap(), b"first payload");
    assert_eq!(budget.expanded_bytes(), 13);

    assert_eq!(package.hash_entry("media/a.bin").unwrap().unwrap().1, 13);
    assert_eq!(budget.expanded_bytes(), 26);
}

#[test]
fn entry_that_exactly_fits_the_budget_is_not_rejected_for_the_probe_byte() {
    let bytes = zip_bytes(&[("media/a.bin", b"first payload")]);
    let budget = std::sync::Arc::new(crate::engine::ResourceBudget::new(13));
    let package = Package::with_limits(&bytes, Some(budget.clone()), 1024).unwrap();

    assert_eq!(package.read("media/a.bin").unwrap(), b"first payload");
    assert_eq!(budget.expanded_bytes(), 13);

    let hash_budget = std::sync::Arc::new(crate::engine::ResourceBudget::new(13));
    let hash_package = Package::with_limits(&bytes, Some(hash_budget.clone()), 1024).unwrap();
    assert_eq!(
        hash_package.hash_entry("media/a.bin").unwrap().unwrap().1,
        13
    );
    assert_eq!(hash_budget.expanded_bytes(), 13);
}

#[test]
fn entry_stream_larger_than_declared_size_is_rejected_before_budget_settles() {
    let mut bytes = zip_bytes(&[("media/a.bin", b"first payload")]);
    let central = bytes
        .windows(4)
        .position(|window| window == b"PK\x01\x02")
        .expect("central directory header");
    bytes[central + 24..central + 28].copy_from_slice(&5u32.to_le_bytes());

    let budget = std::sync::Arc::new(crate::engine::ResourceBudget::new(1024));
    let package = Package::with_limits(&bytes, Some(budget.clone()), 1024).unwrap();

    let error = package.read("media/a.bin").unwrap_err();
    assert!(error.contains("exceeds its declared size"), "{error}");
    assert_eq!(budget.expanded_bytes(), 0);

    let error = package.hash_entry("media/a.bin").unwrap_err();
    assert!(error.contains("exceeds its declared size"), "{error}");
    assert_eq!(budget.expanded_bytes(), 0);
}

#[test]
fn exact_fit_budget_still_rejects_stream_larger_than_declared_size() {
    let mut bytes = zip_bytes(&[("media/a.bin", b"first payload")]);
    let central = bytes
        .windows(4)
        .position(|window| window == b"PK\x01\x02")
        .expect("central directory header");
    bytes[central + 24..central + 28].copy_from_slice(&5u32.to_le_bytes());

    let budget = std::sync::Arc::new(crate::engine::ResourceBudget::new(5));
    let package = Package::with_limits(&bytes, Some(budget.clone()), 1024).unwrap();
    let error = package.read("media/a.bin").unwrap_err();
    assert!(error.contains("exceeds its declared size"), "{error}");
    assert_eq!(budget.expanded_bytes(), 0);

    let hash_budget = std::sync::Arc::new(crate::engine::ResourceBudget::new(5));
    let hash_package = Package::with_limits(&bytes, Some(hash_budget.clone()), 1024).unwrap();
    let error = hash_package.hash_entry("media/a.bin").unwrap_err();
    assert!(error.contains("exceeds its declared size"), "{error}");
    assert_eq!(hash_budget.expanded_bytes(), 0);
}
