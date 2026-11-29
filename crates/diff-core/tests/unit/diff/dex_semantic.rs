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
fn anonymous_class_definition_order_does_not_change_identities() {
    let original_bytes = std::fs::read(fixture("dex/anonymous.dex")).unwrap();
    let reordered_bytes = std::fs::read(fixture("dex/anonymous-reordered.dex")).unwrap();
    let descriptor_order = |bytes: &[u8]| {
        let dex = DexFile::parse(bytes, None).unwrap();
        dex.class_defs
            .iter()
            .map(|class_def| {
                dex.get_type_descriptor(class_def.class_idx)
                    .unwrap()
                    .to_string()
            })
            .collect::<Vec<_>>()
    };
    assert_ne!(
        descriptor_order(&original_bytes),
        descriptor_order(&reordered_bytes),
        "the regression fixture must reorder class definitions"
    );
    let original = DexSemanticModel::build(&original_bytes, None).unwrap();
    let reordered = DexSemanticModel::build(&reordered_bytes, None).unwrap();

    for descriptor in ["Lanon/Host$1;", "Lanon/Host$2;"] {
        let original_key = original.keys_by_descriptor.get(descriptor).unwrap();
        let reordered_key = reordered.keys_by_descriptor.get(descriptor).unwrap();
        assert_eq!(original_key, reordered_key, "{descriptor}");
        let original_identity = original.classes[original_key].enclosing.as_ref().unwrap();
        let reordered_identity = reordered.classes[reordered_key].enclosing.as_ref().unwrap();
        assert_eq!(original_identity, reordered_identity, "{descriptor}");
    }
}

#[test]
fn anonymous_ordering_uses_structure_before_definition_order() {
    let candidate = |descriptor: &str, structure: &str, class_index: usize| EnclosingCandidate {
        descriptor: descriptor.to_string(),
        outer_descriptor: "Lx/Outer;".to_string(),
        method: "both()V".to_string(),
        site: None,
        fallback_site: None,
        structure_key: structure.to_string(),
        capture_key: String::new(),
        class_index,
    };
    let mut candidates = vec![
        candidate("Lx/Outer$2;", "structure-b", 0),
        candidate("Lx/Outer$1;", "structure-a", 1),
    ];
    order_candidates(&mut candidates);
    assert_eq!(candidates[0].structure_key, "structure-a");
    assert_eq!(candidates[1].structure_key, "structure-b");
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
