//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn catalog_aliases_are_unique() {
    let mut seen = std::collections::BTreeSet::new();
    for info in FORMATS {
        assert!(seen.insert(info.name), "duplicate format {}", info.name);
        for alias in info.aliases {
            if *alias != info.name {
                assert!(seen.insert(*alias), "duplicate alias {alias}");
            }
        }
    }
}

#[test]
fn examples_use_format_extensions_and_special_inputs() {
    let json = find_exact("json").expect("json format");
    assert_eq!(
        example_command(json),
        "diff-everything old.json new.json --detail full"
    );
    let code = find_exact("code").expect("code format");
    assert!(example_command(code).contains("old.rs new.rs"));
    let directory = find_exact("directory").expect("directory format");
    assert!(example_command(directory).contains("left/ right/"));
    let history = find_exact("git-history").expect("git history format");
    assert!(example_command(history).contains("--git-history"));
}

#[test]
fn categories_aliases_and_search_are_discoverable() {
    assert_eq!(find_category("images"), Some("Images and media"));
    assert_eq!(find_category("mail"), Some("Documents and mail"));
    assert_eq!(find_category("does-not-exist"), None);
    let yaml = find_exact(".YML").expect("case-insensitive alias");
    assert_eq!(yaml.name, "yaml");
    let parquet = find_exact("parquet").expect("parquet format");
    let matches = search_match(parquet, "parquet");
    assert!(matches.iter().any(|line| line == "name"));
    assert!(matches.iter().any(|line| line.starts_with("alias")));
    assert!(search_match(parquet, "zzzz-no-match").is_empty());
}

#[test]
fn related_options_include_category_and_note_flags() {
    let pdf = find_exact("pdf").expect("pdf format");
    let options = related_options(pdf);
    for expected in ["--pdf-visual", "--ocr", "--pdf-max-pages", "--no-limits"] {
        assert!(
            options.iter().any(|option| option == expected),
            "missing {expected} in {options:?}"
        );
    }
    let json = find_exact("json").expect("json format");
    let options = related_options(json);
    assert!(options.iter().any(|option| option == "--max-rows"));
    assert!(options.iter().any(|option| option == "--no-limits"));
}
