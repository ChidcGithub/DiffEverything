//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

const SAMPLE: &str = r#"
com.example.Outer -> a.b:
    int count -> a
    java.lang.String[] names -> b
    void run(java.lang.String,int) -> c
    1:1:void lambda$run$0() -> d
com.example.Helper -> a.c:
    void help() -> a
"#;

#[test]
fn maps_classes_methods_and_fields() {
    let mapping = ProguardMapping::parse(SAMPLE).unwrap();
    assert_eq!(
        mapping.map_class_descriptor("La/b;"),
        Some("Lcom/example/Outer;")
    );
    assert_eq!(mapping.map_descriptor("[La/b;"), "[Lcom/example/Outer;");

    let method = mapping.method_name(
        "La/b;",
        "c",
        &["Ljava/lang/String;".into(), "I".into()],
        "V",
    );
    assert_eq!(method.name, "run");
    assert!(method.mapped);
    assert!(!method.obfuscated);

    let lambda = mapping.method_name("La/b;", "d", &[], "V");
    assert_eq!(lambda.name, "lambda$run$0");
    assert!(lambda.mapped);

    let field = mapping.field_name("La/b;", "b", "[Ljava/lang/String;");
    assert_eq!(field.name, "names");
    assert!(field.mapped);
}

#[test]
fn falls_back_to_obfuscated_names() {
    let mapping = ProguardMapping::parse(SAMPLE).unwrap();
    let class = mapping.class_name("La/z;");
    assert_eq!(class.name, "La/z;");
    assert!(!class.mapped);
    assert!(class.obfuscated);

    let method = mapping.method_name("La/z;", "x", &[], "V");
    assert_eq!(method.name, "x");
    assert!(!method.mapped);
    assert!(method.obfuscated);
}

#[test]
fn converts_java_types_to_descriptors() {
    assert_eq!(source_type_to_descriptor("int"), Some("I".into()));
    assert_eq!(
        source_type_to_descriptor("java.lang.String[]"),
        Some("[Ljava/lang/String;".into())
    );
    assert_eq!(
        source_type_to_descriptor("com.example.Outer$Inner"),
        Some("Lcom/example/Outer$Inner;".into())
    );
}
