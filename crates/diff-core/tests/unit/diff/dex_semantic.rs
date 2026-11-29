//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

#[test]
fn anonymous_classes_use_enclosing_method_and_ordinal_keys() {
    let bytes = std::fs::read(fixture("dex/anonymous.dex")).unwrap();
    let model = DexSemanticModel::build(&bytes, None).unwrap();
    let mut anonymous: Vec<_> = model
        .classes
        .values()
        .filter_map(|class| class.enclosing.as_ref().map(|identity| (class, identity)))
        .collect();
    anonymous.sort_by_key(|(_, identity)| identity.ordinal);
    assert_eq!(anonymous.len(), 2);
    assert_eq!(anonymous[0].1.ordinal, 0);
    assert_eq!(anonymous[1].1.ordinal, 1);
    assert_eq!(anonymous[0].1.outer, anonymous[1].1.outer);
    assert_eq!(anonymous[0].1.method, anonymous[1].1.method);
    assert!(anonymous[0].1.method.contains("both()"));
    assert_ne!(anonymous[0].0.key, anonymous[1].0.key);
    assert!(!anonymous[0].0.key.contains("$1"));
    assert!(!anonymous[1].0.key.contains("$2"));
}

#[test]
fn lambda_keys_ignore_compiler_generated_names() {
    let first = lambda_key(
        "Lcom/example/Main;",
        "run()V",
        0,
        "bootstrap=LambdaMetafactory",
    );
    let second = lambda_key(
        "Lcom/example/Main;",
        "run()V",
        0,
        "bootstrap=LambdaMetafactory",
    );
    assert_eq!(first, second);
    assert!(!first.contains("$1"));
    assert!(!first.contains("lambda$"));
    assert_ne!(
        first,
        lambda_key(
            "Lcom/example/Main;",
            "run()V",
            1,
            "bootstrap=LambdaMetafactory"
        )
    );
    assert_ne!(
        first,
        lambda_key("Lcom/example/Main;", "run()V", 0, "bootstrap=Other")
    );
}

#[test]
fn snapshots_mark_unmapped_names_obfuscated() {
    let class = ClassSemantics {
        descriptor: "La;".to_string(),
        key: "La;".to_string(),
        display: "La;".to_string(),
        mapped: false,
        obfuscated: true,
        access_flags: 0,
        superclass: None,
        interfaces: Vec::new(),
        structure_key: String::new(),
        fields: BTreeMap::new(),
        methods: BTreeMap::new(),
        enclosing: None,
    };
    let snapshot = class.snapshot("La;");
    assert!(snapshot.contains("[obfuscated]"), "{snapshot}");
}
