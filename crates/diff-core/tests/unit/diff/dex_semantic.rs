//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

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
    };
    let snapshot = class.snapshot("La;");
    assert!(snapshot.contains("[obfuscated]"), "{snapshot}");
}
