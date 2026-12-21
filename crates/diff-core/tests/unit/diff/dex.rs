//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use std::io::Read as _;
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

#[test]
fn decompiles_dex_to_java() {
    let bytes = std::fs::read(fixture("dex/test1.dex")).unwrap();
    let source = decompile_dex(&bytes).unwrap();
    assert!(source.contains("class "), "{source}");
    assert!(source.contains("BuildConfig"), "{source}");
}

#[test]
fn decompiled_classes_are_deterministic_and_sorted() {
    let bytes = std::fs::read(fixture("dex/test1.dex")).unwrap();
    let classes = decompile_dex_classes(&bytes).unwrap();
    assert!(classes.len() > 1);
    let keys: Vec<_> = classes.keys().cloned().collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);

    let source = decompile_dex(&bytes).unwrap();
    let headers: Vec<&str> = source
        .lines()
        .filter(|line| line.starts_with("// class "))
        .collect();
    assert_eq!(headers.len(), classes.len());
    assert!(
        headers.windows(2).all(|pair| pair[0] <= pair[1]),
        "{headers:?}"
    );
    assert_eq!(source, decompile_dex(&bytes).unwrap());
}

#[test]
fn subset_decompilation_matches_full_class_sources() {
    let bytes = std::fs::read(fixture("dex/test1.dex")).unwrap();
    let full = decompile_dex_classes(&bytes).unwrap();
    let dex = DexFile::parse(&bytes, None).unwrap();
    let indices: Vec<usize> = dex
        .class_defs
        .iter()
        .enumerate()
        .filter(|(index, _)| !dex.class_def_is_shadowed(*index))
        .map(|(index, _)| index)
        .collect();
    let subset = decompile_indices(&dex, &bytes, &indices);
    assert_eq!(subset, full);
    assert!(decompile_indices(&dex, &bytes, &[]).is_empty());
}

#[test]
fn invalid_and_truncated_dex_report_errors() {
    let invalid = b"not a dex file";
    let error = decompile_dex_classes(invalid).unwrap_err();
    assert!(error.contains("DEX parse"), "{error}");

    let left = std::fs::read(fixture("dex/test1.dex")).unwrap();
    let error = compare_dex(&left, invalid, 3, 200, None).unwrap_err();
    assert!(error.contains("DEX parse (right)"), "{error}");
    assert!(decompile_dex(&left[..4]).is_err());
}

#[test]
fn labels_unmapped_obfuscated_classes() {
    assert_eq!(class_label("Lc/k/a;", None), "Lc/k/a; [obfuscated]");
    assert_eq!(
        class_label("Lcom/example/MainActivity;", None),
        "Lcom/example/MainActivity;"
    );
}

#[test]
fn identical_dex_has_no_changes() {
    let left = std::fs::read(fixture("dex/test1.dex")).unwrap();
    let diff = compare_dex(&left, &left, 3, 200, None).unwrap();
    assert_eq!(diff.added_lines, 0, "{:?}", diff.hunks);
    assert_eq!(diff.removed_lines, 0, "{:?}", diff.hunks);
    assert!(diff.hunks.is_empty(), "{:?}", diff.hunks);
}

#[test]
fn detects_changed_string_constant_semantically() {
    let left = std::fs::read(fixture("dex/test1.dex")).unwrap();
    let right = std::fs::read(fixture("dex/test2.dex")).unwrap();
    let diff = compare_dex(&left, &right, 3, 200, None).unwrap();
    assert!(
        diff.added_lines > 0 || diff.removed_lines > 0,
        "{:?}",
        diff.hunks
    );
    let text = diff
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("2015"), "{text}");
    assert!(text.contains("2016"), "{text}");
}

fn apk_dex(path: &PathBuf) -> Vec<u8> {
    let file = std::fs::File::open(path).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    let mut entry = archive.by_name("classes.dex").unwrap();
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes).unwrap();
    bytes
}

#[test]
fn compares_apk_dex_without_noise_for_debug_names() {
    let left = apk_dex(&fixture("apk/code-old.apk"));
    let right = apk_dex(&fixture("apk/code-new.apk"));
    let diff = compare_dex(&left, &right, 3, 200, None).unwrap();
    let text = diff
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("DEX class summary"), "{text}");
    assert!(text.contains("class Lc/k/BuildConfig;"), "{text}");
}

fn diff_text(diff: &TextDiff) -> String {
    diff.hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn folds_resource_classes_by_default_and_can_expand_or_ignore_them() {
    let left = std::fs::read(fixture("dex/test1.dex")).unwrap();
    let mut right = left.clone();
    // Change only R$string's static resource ID (0x7f040000 -> 0x7e040000).
    let pattern = 0x7f04_0000u32.to_le_bytes();
    let position = right
        .windows(pattern.len())
        .position(|window| window == pattern)
        .expect("R$string static value");
    right[position..position + 4].copy_from_slice(&0x7e04_0000u32.to_le_bytes());
    fix_dex_checksum(&mut right);

    let folded = compare_dex(&left, &right, 400, 200, None).unwrap();
    let text = diff_text(&folded);
    assert!(text.contains("generated classes summarized"), "{text}");
    assert!(text.contains("folded generated changes"), "{text}");
    assert!(text.contains("DEX class summary"), "{text}");
    assert!(!text.contains("class Lcom/example/R$string;"), "{text}");

    let included = compare_dex_with_options(
        &left,
        &right,
        400,
        200,
        None,
        DexCompareOptions {
            generated: DexGeneratedClasses::Include,
        },
    )
    .unwrap();
    let included_text = diff_text(&included);
    assert!(
        included_text.contains("class Lcom/example/R$string;"),
        "{included_text}"
    );
    assert!(
        !included_text.contains("folded generated changes"),
        "{included_text}"
    );

    let ignored = compare_dex_with_options(
        &left,
        &right,
        400,
        200,
        None,
        DexCompareOptions {
            generated: DexGeneratedClasses::Ignore,
        },
    )
    .unwrap();
    assert_eq!(ignored.added_lines, 0, "{:?}", ignored.hunks);
    assert_eq!(ignored.removed_lines, 0, "{:?}", ignored.hunks);
    let ignored_text = diff_text(&ignored);
    assert!(ignored_text.is_empty(), "{ignored_text}");
}

#[test]
fn classifies_resource_and_synthetic_classes() {
    let bytes = std::fs::read(fixture("dex/test1.dex")).unwrap();
    let model = DexSemanticModel::build(&bytes, None).unwrap();
    let resource = model.classes.get("Lcom/example/R$string;").unwrap();
    assert!(resource.is_resource_class());
    assert!(resource.is_generated_class());
    let build_config = model.classes.get("Lcom/example/BuildConfig;").unwrap();
    assert!(!build_config.is_resource_class());
    assert!(!build_config.is_generated_class());
    assert!(crate::diff::dex_semantic::is_generated_class_name(
        "Lcom/example/Foo$$ExternalSyntheticLambda0;"
    ));
    assert!(crate::diff::dex_semantic::is_generated_class_name(
        "Lcom/example/Foo$$Lambda$1;"
    ));
    assert!(!crate::diff::dex_semantic::is_generated_class_name(
        "Lcom/example/Foo;"
    ));
}

#[test]
fn compares_dex_with_semantic_method_view() {
    let left = std::fs::read(fixture("dex/test1.dex")).unwrap();
    let right = std::fs::read(fixture("dex/test2.dex")).unwrap();
    let diff = compare_dex(&left, &right, 400, 200, None).unwrap();
    let text = diff
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("method-level semantic comparison"), "{text}");
    assert!(text.contains("ConstString"), "{text}");
}

fn rename_descriptor(bytes: &mut [u8], from: &str, to: &str) {
    assert_eq!(from.len(), to.len(), "descriptor rename must keep length");
    let from = from.as_bytes();
    let to = to.as_bytes();
    let mut position = 0;
    while let Some(offset) = bytes[position..]
        .windows(from.len())
        .position(|window| window == from)
    {
        let start = position + offset;
        bytes[start..start + to.len()].copy_from_slice(to);
        position = start + to.len();
    }
}

fn fix_dex_checksum(bytes: &mut [u8]) {
    let mut a = 1u32;
    let mut b = 0u32;
    for byte in &bytes[12..] {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    bytes[8..12].copy_from_slice(&((b << 16) | a).to_le_bytes());
}

#[test]
fn matches_same_shaped_anonymous_classes_by_enclosing_ordinal() {
    let left = std::fs::read(fixture("dex/anonymous.dex")).unwrap();
    let mut right = left.clone();
    rename_descriptor(&mut right, "Lanon/Host$1;", "Lanon/Host$a;");
    rename_descriptor(&mut right, "Lanon/Host$2;", "Lanon/Host$b;");
    fix_dex_checksum(&mut right);
    let diff = compare_dex(&left, &right, 400, 200, None).unwrap();
    let text = diff
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("common=3"), "{text}");
    assert!(text.contains("only-left=0 only-right=0"), "{text}");
    assert!(text.contains("ordinal=0"), "{text}");
    assert!(text.contains("ordinal=1"), "{text}");
}

#[test]
fn matches_renamed_class_structurally() {
    let left = std::fs::read(fixture("dex/test1.dex")).unwrap();
    let mut right = left.clone();
    rename_descriptor(
        &mut right,
        "Lcom/example/MainActivity;",
        "Lcom/example/RenamedMainA;",
    );
    fix_dex_checksum(&mut right);
    let diff = compare_dex(&left, &right, 400, 200, None).unwrap();
    let text = diff
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("common=7 changed=1 only-left=0 only-right=0"),
        "{text}"
    );
    assert!(text.contains("structurally matched"), "{text}");
}

#[test]
fn applies_proguard_mapping_to_class_headers() {
    let left = std::fs::read(fixture("dex/test1.dex")).unwrap();
    let right = std::fs::read(fixture("dex/test2.dex")).unwrap();
    // In mapping.txt the left side is the original name and the right side is
    // the name found in the APK. These fixtures use original-looking names, so
    // map that descriptor to a synthetic original to exercise the lookup.
    let mapping = ProguardMapping::parse(
        "x.y -> com.example.MainActivity:\n    void processData(android.os.Bundle) -> onCreate\n",
    )
    .unwrap();
    let diff = compare_dex(&left, &right, 400, 200, Some(&mapping)).unwrap();
    let text = diff
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Lx/y;"), "{text}");
    assert!(text.contains("processData(Landroid/os/Bundle;)V"), "{text}");
    assert!(text.contains("[mapped]"), "{text}");
}
