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
    assert_eq!(source_type_to_descriptor("int[][]"), Some("[[I".into()));
    assert_eq!(
        source_type_to_descriptor("com.example.Outer$Inner"),
        Some("Lcom/example/Outer$Inner;".into())
    );
    assert_eq!(source_type_to_descriptor("int x"), None);
    assert_eq!(source_type_to_descriptor("int [ ]"), None);
    assert_eq!(source_type_to_descriptor(""), None);
    assert_eq!(source_name_to_descriptor("bad class"), None);
    assert_eq!(
        source_name_to_descriptor("com.example.Outer$Inner"),
        Some("Lcom/example/Outer$Inner;".into())
    );
}

#[test]
fn maps_array_and_inner_class_descriptors_in_signatures() {
    let mapping = ProguardMapping::parse(SAMPLE).unwrap();
    assert_eq!(mapping.map_descriptor("[[La/b;"), "[[Lcom/example/Outer;");

    let typed = ProguardMapping::parse(
        "com.example.Outer -> a.b:\n    java.lang.String[] run(com.example.Outer[][],int) -> c\n",
    )
    .unwrap();
    let method = typed.method_name(
        "La/b;",
        "c",
        &["[[La/b;".into(), "I".into()],
        "Ljava/lang/String;",
    );
    assert_eq!(method.name, "run");
    assert!(method.mapped);
}

#[test]
fn handles_bom_crlf_tabs_and_flexible_arrow_whitespace() {
    let mapping = ProguardMapping::parse(
        "\u{feff}# R8 mapping\r\ncom.example.Outer\t->\ta.b:\r\n\tint\tcount\t->\ta\r\n\t1:1:void\trun(java.lang.String,int)\t->\tc\r\n",
    )
    .unwrap();
    assert_eq!(
        mapping.map_class_descriptor("La/b;"),
        Some("Lcom/example/Outer;")
    );
    let field = mapping.field_name("La/b;", "a", "I");
    assert_eq!(field.name, "count");
    assert!(field.mapped);
    let method = mapping.method_name(
        "La/b;",
        "c",
        &["Ljava/lang/String;".into(), "I".into()],
        "V",
    );
    assert_eq!(method.name, "run");
    assert!(method.mapped);
}

#[test]
fn r8_inline_frames_do_not_shadow_the_direct_method() {
    let mapping = ProguardMapping::parse(
        "com.example.Inline -> a.c:\n    10:12:void com.example.Util.helper(java.lang.String):20:22 -> a\n    10:12:void run(java.lang.String):15 -> a\ncom.example.Standalone -> a.d:\n    1:1:void com.example.Util.solo():5 -> s\n",
    )
    .unwrap();
    let method = mapping.method_name("La/c;", "a", &["Ljava/lang/String;".into()], "V");
    assert_eq!(method.name, "run");
    assert!(method.mapped);

    let standalone = mapping.method_name("La/d;", "s", &[], "V");
    assert_eq!(standalone.name, "solo");
    assert!(standalone.mapped);
}

#[test]
fn duplicate_class_lines_and_member_entries_are_merged_and_deduplicated() {
    let mapping = ProguardMapping::parse(
        "com.example.Outer -> a.b:\n    int count -> a\ncom.example.Outer -> a.b:\n    java.lang.String name -> b\n    void run() -> c\n",
    )
    .unwrap();
    assert_eq!(
        mapping.map_class_descriptor("La/b;"),
        Some("Lcom/example/Outer;")
    );
    assert_eq!(mapping.field_name("La/b;", "a", "I").name, "count");
    assert_eq!(
        mapping.field_name("La/b;", "b", "Ljava/lang/String;").name,
        "name"
    );
    assert_eq!(mapping.method_name("La/b;", "c", &[], "V").name, "run");

    let overloads = ProguardMapping::parse(
        "com.example.Overloads -> a.o:\n    void process(int) -> a\n    void process(java.lang.String) -> a\n    1:2:void process(int) -> a\ncom.example.Conflict -> a.x:\n    void first(int) -> a\n    void second(java.lang.String) -> a\n",
    )
    .unwrap();
    assert_eq!(
        overloads.method_name("La/o;", "a", &["I".into()], "V").name,
        "process"
    );
    let fallback = overloads.method_name("La/o;", "a", &["J".into()], "V");
    assert_eq!(fallback.name, "process");
    assert!(fallback.mapped);

    let conflict = overloads.method_name("La/x;", "a", &[], "V");
    assert_eq!(conflict.name, "a");
    assert!(!conflict.mapped);
    assert!(conflict.obfuscated);
}

#[test]
fn duplicate_fields_with_same_original_are_unambiguous() {
    let mapping = ProguardMapping::parse(
        "com.example.Fields -> a.y:\n    int value -> a\n    long value -> a\ncom.example.FieldConflict -> a.z:\n    int one -> a\n    long two -> a\n",
    )
    .unwrap();
    let field = mapping.field_name("La/y;", "a", "F");
    assert_eq!(field.name, "value");
    assert!(field.mapped);
    let conflict = mapping.field_name("La/z;", "a", "F");
    assert_eq!(conflict.name, "a");
    assert!(!conflict.mapped);
}

#[test]
fn malformed_class_lines_reset_current_class_and_bad_members_are_ignored() {
    let mapping = ProguardMapping::parse(
        "com.example.Good -> a.b:\n    int count -> a\nnot a class line\n    void stolen() -> b\nbad class name -> a.d:\n    void alsoStolen() -> c\ncom.example.Other -> a.e:\n    void ok() -> c\ncom.example.Bad -> a.f:\n    int two words -> x\n    java.lang.String name -> y\n    void bad(int x) -> z\n    void good() -> g\n    void bad2(int) extra -> q\n",
    )
    .unwrap();
    assert_eq!(
        mapping.map_class_descriptor("La/b;"),
        Some("Lcom/example/Good;")
    );
    assert_eq!(mapping.field_name("La/b;", "a", "I").name, "count");
    assert!(!mapping.method_name("La/b;", "b", &[], "V").mapped);
    assert!(!mapping.class_name("La/d;").mapped);
    assert_eq!(mapping.method_name("La/e;", "c", &[], "V").name, "ok");

    assert!(!mapping.field_name("La/f;", "x", "I").mapped);
    assert_eq!(
        mapping.field_name("La/f;", "y", "Ljava/lang/String;").name,
        "name"
    );
    assert!(!mapping.method_name("La/f;", "z", &["I".into()], "V").mapped);
    assert_eq!(mapping.method_name("La/f;", "g", &[], "V").name, "good");
    assert!(!mapping.method_name("La/f;", "q", &["I".into()], "V").mapped);
}
