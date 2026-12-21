//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use droidsaw_dex::annotation::{
    AnnotationDirectoryItem, AnnotationItem, FieldAnnotation, MethodAnnotation, ParameterAnnotation,
};
use droidsaw_dex::decode::{
    CatchHandler, CodeItem, Instruction, PayloadData, RegList, TryItem, TypedCatch,
};
use droidsaw_dex::ids::{
    CallSiteIdx, FieldIdx, MethodHandleIdx, MethodIdx, ProtoIdx, StringIdx, TypeIdx,
};
use droidsaw_dex::parser::MethodHandleItem;
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

fn parsed_fixture(relative: &str) -> (Vec<u8>, DexFile) {
    let bytes = std::fs::read(fixture(relative)).unwrap();
    let dex = DexFile::parse(&bytes, None).unwrap();
    (bytes, dex)
}

fn string_index(dex: &DexFile, target: &str) -> u32 {
    (0..dex.strings.len())
        .find(|index| {
            u32::try_from(*index)
                .ok()
                .and_then(|index| dex.get_string(StringIdx(index)).ok())
                == Some(target)
        })
        .and_then(|index| u32::try_from(index).ok())
        .unwrap()
}

fn int_annotation(visibility: u8, type_idx: u32, value: i32) -> AnnotationItem {
    AnnotationItem {
        visibility,
        annotation: EncodedAnnotation {
            type_idx: TypeIdx(type_idx),
            elements: BTreeMap::from([(StringIdx(39), EncodedValue::Int(value))]),
        },
    }
}

fn class_def_index(dex: &DexFile, descriptor: &str) -> usize {
    dex.class_defs
        .iter()
        .position(|class_def| dex.get_type_descriptor(class_def.class_idx).ok() == Some(descriptor))
        .unwrap()
}

fn semantic_class(descriptor: &str, structure_key: &str) -> ClassSemantics {
    ClassSemantics {
        descriptor: descriptor.to_string(),
        key: descriptor.to_string(),
        display: descriptor.to_string(),
        mapped: false,
        obfuscated: false,
        access_flags: 0,
        synthetic: false,
        superclass: None,
        interfaces: Vec::new(),
        structure_key: structure_key.to_string(),
        fields: BTreeMap::new(),
        methods: BTreeMap::new(),
        annotations: Vec::new(),
        enclosing: None,
        malformed: false,
    }
}

fn test_instruction(addr: u32, op: Opcode, size: u8, target: Option<u32>) -> Instruction {
    Instruction {
        addr,
        op,
        size,
        dst: None,
        src: RegList::empty(),
        literal: 0,
        target,
        pool_idx: None,
    }
}

fn test_code_item(
    instructions: Vec<Instruction>,
    payloads: BTreeMap<u32, PayloadData>,
    tries: Vec<TryItem>,
    catch_handlers: Vec<CatchHandler>,
) -> CodeItem {
    CodeItem {
        registers_size: 4,
        ins_size: 0,
        outs_size: 0,
        debug_info_off: 0,
        instructions,
        tries,
        catch_handlers,
        payloads,
        invariant_violations: Vec::new(),
    }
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
        synthetic: false,
        superclass: None,
        interfaces: Vec::new(),
        structure_key: String::new(),
        fields: BTreeMap::new(),
        methods: BTreeMap::new(),
        annotations: Vec::new(),
        enclosing: None,
        malformed: false,
    };
    let snapshot = class.snapshot("La;");
    assert!(snapshot.contains("[obfuscated]"), "{snapshot}");
}

#[test]
fn class_synthetic_flag_marks_generated_classes() {
    let (bytes, mut dex) = parsed_fixture("dex/test1.dex");
    let index = class_def_index(&dex, "Lcom/example/BuildConfig;");
    dex.class_defs[index].access_flags |= SYNTHETIC_FLAG;
    let model = DexSemanticModel::build_from_dex(&dex, &bytes, None).unwrap();
    let class = model.classes.get("Lcom/example/BuildConfig;").unwrap();
    assert!(class.synthetic);
    assert!(class.is_generated_class());
    assert!(!class.is_resource_class());
}

#[test]
fn class_annotations_are_compared_and_sorted_canonically() {
    let (bytes, base_dex) = parsed_fixture("dex/test1.dex");
    let baseline = DexSemanticModel::build_from_dex(&base_dex, &bytes, None).unwrap();
    let class_index = class_def_index(&base_dex, "Lcom/example/BuildConfig;");

    let annotated_model = |visibility: u8, set_entries: Vec<u32>| {
        let mut dex = DexFile::parse(&bytes, None).unwrap();
        let item_a = 0x91001;
        let item_b = 0x91002;
        let set = 0x91010;
        let directory = 0x91020;
        dex.annotation_items
            .insert(item_a, int_annotation(visibility, 12, 1));
        dex.annotation_items.insert(
            item_b,
            AnnotationItem {
                visibility: 1,
                annotation: EncodedAnnotation {
                    type_idx: TypeIdx(11),
                    elements: BTreeMap::from([(StringIdx(33), EncodedValue::String(StringIdx(0)))]),
                },
            },
        );
        dex.annotation_sets.insert(set, set_entries);
        dex.annotations.insert(
            directory,
            AnnotationDirectoryItem {
                class_annotations_off: set,
                fields: Vec::new(),
                methods: Vec::new(),
                parameters: Vec::new(),
            },
        );
        dex.class_defs[class_index].annotations_off = directory;
        DexSemanticModel::build_from_dex(&dex, &bytes, None).unwrap()
    };

    let base_class = baseline.classes.get("Lcom/example/BuildConfig;").unwrap();
    let annotated = annotated_model(1, vec![0x91001, 0x91002]);
    let annotated_class = annotated.classes.get("Lcom/example/BuildConfig;").unwrap();
    assert!(!base_class.equivalent(annotated_class));
    assert_eq!(
        annotated_class.annotations,
        vec![
            "runtime @Ldalvik/annotation/InnerClass;(name=\"<init>\")".to_string(),
            "runtime @Ldalvik/annotation/MemberClasses;(value=1)".to_string(),
        ]
    );
    let snapshot = annotated_class.snapshot("Lcom/example/BuildConfig;");
    assert!(
        snapshot.contains("annotation runtime @Ldalvik/annotation/MemberClasses;(value=1)"),
        "{snapshot}"
    );

    let reordered = annotated_model(1, vec![0x91002, 0x91001]);
    let reordered_class = reordered.classes.get("Lcom/example/BuildConfig;").unwrap();
    assert_eq!(annotated_class.annotations, reordered_class.annotations);
    assert!(annotated_class.equivalent(reordered_class));

    let build_visibility = annotated_model(0, vec![0x91001]);
    let build_class = build_visibility
        .classes
        .get("Lcom/example/BuildConfig;")
        .unwrap();
    assert!(!annotated_class.equivalent(build_class));
    assert!(build_class.annotations[0].starts_with("build @"));
}

#[test]
fn field_method_and_parameter_annotations_are_compared() {
    let (bytes, base_dex) = parsed_fixture("dex/test1.dex");
    let baseline = DexSemanticModel::build_from_dex(&base_dex, &bytes, None).unwrap();

    let field_class_index = class_def_index(&base_dex, "Lcom/example/BuildConfig;");
    let field_class_type = base_dex.class_defs[field_class_index].class_idx;
    let field_idx = base_dex
        .fields
        .iter()
        .position(|field| field.class_idx == field_class_type)
        .unwrap();
    let method_class_index = class_def_index(&base_dex, "Lcom/example/MainActivity;");
    let method_class_type = base_dex.class_defs[method_class_index].class_idx;
    let method_idx = base_dex
        .methods
        .iter()
        .position(|method| {
            method.class_idx == method_class_type
                && base_dex.get_string(method.name_idx).ok() == Some("onCreate")
        })
        .unwrap();

    let mut dex = DexFile::parse(&bytes, None).unwrap();
    let field_item = 0x92001;
    let field_set = 0x92002;
    let field_directory = 0x92003;
    dex.annotation_items
        .insert(field_item, int_annotation(1, 12, 7));
    dex.annotation_sets.insert(field_set, vec![field_item]);
    dex.annotations.insert(
        field_directory,
        AnnotationDirectoryItem {
            class_annotations_off: 0,
            fields: vec![FieldAnnotation {
                field_idx: FieldIdx(u32::try_from(field_idx).unwrap()),
                annotations_off: field_set,
            }],
            methods: Vec::new(),
            parameters: Vec::new(),
        },
    );
    dex.class_defs[field_class_index].annotations_off = field_directory;

    let method_item = 0x92101;
    let param_item = 0x92102;
    let method_set = 0x92103;
    let param_set = 0x92104;
    let param_ref_list = 0x92105;
    let method_directory = 0x92106;
    dex.annotation_items
        .insert(method_item, int_annotation(1, 12, 5));
    dex.annotation_items
        .insert(param_item, int_annotation(0, 11, 9));
    dex.annotation_sets.insert(method_set, vec![method_item]);
    dex.annotation_sets.insert(param_set, vec![param_item]);
    dex.annotation_set_ref_lists
        .insert(param_ref_list, vec![param_set, 0]);
    dex.annotations.insert(
        method_directory,
        AnnotationDirectoryItem {
            class_annotations_off: 0,
            fields: Vec::new(),
            methods: vec![MethodAnnotation {
                method_idx: MethodIdx(u32::try_from(method_idx).unwrap()),
                annotations_off: method_set,
            }],
            parameters: vec![ParameterAnnotation {
                method_idx: MethodIdx(u32::try_from(method_idx).unwrap()),
                annotations_off: param_ref_list,
            }],
        },
    );
    dex.class_defs[method_class_index].annotations_off = method_directory;

    let annotated = DexSemanticModel::build_from_dex(&dex, &bytes, None).unwrap();
    let field_class = annotated.classes.get("Lcom/example/BuildConfig;").unwrap();
    let field = field_class
        .fields
        .values()
        .find(|field| {
            field
                .annotations
                .iter()
                .any(|value| value.contains("value=7"))
        })
        .expect("annotated field");
    assert_eq!(
        field.annotations,
        vec!["runtime @Ldalvik/annotation/MemberClasses;(value=7)".to_string()]
    );
    assert!(
        !baseline
            .classes
            .get("Lcom/example/BuildConfig;")
            .unwrap()
            .equivalent(field_class)
    );
    assert!(
        field_class
            .snapshot("Lcom/example/BuildConfig;")
            .contains("annotation runtime @Ldalvik/annotation/MemberClasses;(value=7)")
    );

    let method_class = annotated.classes.get("Lcom/example/MainActivity;").unwrap();
    let method = method_class
        .methods
        .values()
        .find(|method| method.display.starts_with("onCreate"))
        .unwrap();
    assert_eq!(
        method.annotations,
        vec!["runtime @Ldalvik/annotation/MemberClasses;(value=5)".to_string()]
    );
    assert_eq!(
        method.parameter_annotations,
        vec![vec![
            "build @Ldalvik/annotation/InnerClass;(value=9)".to_string()
        ]]
    );
    assert!(
        !baseline
            .classes
            .get("Lcom/example/MainActivity;")
            .unwrap()
            .equivalent(method_class)
    );
    let snapshot = method_class.snapshot("Lcom/example/MainActivity;");
    assert!(
        snapshot.contains("param[0] annotation build @Ldalvik/annotation/InnerClass;(value=9)")
    );
}

#[test]
fn call_sites_include_all_bootstrap_args_and_support_field_handles() {
    let (_, mut dex) = parsed_fixture("dex/test1.dex");
    let boot_method = u32::try_from(
        dex.methods
            .iter()
            .position(|method| dex.get_string(method.name_idx).ok() == Some("onCreate"))
            .unwrap(),
    )
    .unwrap();
    let impl_method = u32::try_from(
        dex.methods
            .iter()
            .position(|method| dex.get_string(method.name_idx).ok() == Some("setContentView"))
            .unwrap(),
    )
    .unwrap();
    let field_idx = u32::try_from(
        dex.fields
            .iter()
            .position(|field| dex.get_string(field.name_idx).ok() == Some("DEBUG"))
            .unwrap(),
    )
    .unwrap();
    dex.method_handles.clear();
    dex.method_handles.push(MethodHandleItem {
        kind: 5,
        field_or_method_id: u16::try_from(boot_method).unwrap(),
    });
    dex.method_handles.push(MethodHandleItem {
        kind: 5,
        field_or_method_id: u16::try_from(impl_method).unwrap(),
    });
    dex.method_handles.push(MethodHandleItem {
        kind: 0,
        field_or_method_id: u16::try_from(field_idx).unwrap(),
    });

    let expected_impl = method_reference(&dex, MethodIdx(impl_method), None).unwrap();
    let expected_field = field_reference(&dex, FieldIdx(field_idx), None).unwrap();
    assert_eq!(
        method_handle_reference(&dex, MethodHandleIdx(2), None),
        Some(expected_field)
    );

    let sam_string = string_index(&dex, "onCreate");
    let bootstrap = EncodedValue::MethodHandle(MethodHandleIdx(0));
    let sam = EncodedValue::String(StringIdx(sam_string));
    let method_type_0 = EncodedValue::MethodType(ProtoIdx(0));
    let method_type_1 = EncodedValue::MethodType(ProtoIdx(1));
    let impl_handle = EncodedValue::MethodHandle(MethodHandleIdx(1));
    dex.call_site_ids.clear();
    dex.call_site_ids
        .extend([0x93000, 0x93010, 0x93020, 0x93030]);
    dex.encoded_arrays.insert(
        0x93000,
        vec![
            bootstrap.clone(),
            sam.clone(),
            method_type_0.clone(),
            impl_handle.clone(),
            method_type_0.clone(),
        ],
    );
    dex.encoded_arrays.insert(
        0x93010,
        vec![
            bootstrap.clone(),
            sam.clone(),
            method_type_0.clone(),
            method_type_0.clone(),
            impl_handle.clone(),
            method_type_0.clone(),
        ],
    );
    dex.encoded_arrays.insert(
        0x93020,
        vec![bootstrap.clone(), sam.clone(), method_type_0.clone()],
    );
    dex.encoded_arrays.insert(
        0x93030,
        vec![bootstrap, sam, method_type_1, impl_handle, method_type_0],
    );

    let (reference, implementation, bootstrap_ref) =
        call_site_reference(&dex, CallSiteIdx(0), None).unwrap();
    assert_eq!(implementation.as_deref(), Some(expected_impl.as_str()));
    assert!(
        reference.contains(&format!("impl={expected_impl}")),
        "{reference}"
    );
    assert!(reference.contains("args=["), "{reference}");
    assert!(bootstrap_ref.contains("onCreate"), "{bootstrap_ref}");

    let (_, alternate_implementation, _) = call_site_reference(&dex, CallSiteIdx(1), None).unwrap();
    assert_eq!(
        alternate_implementation.as_deref(),
        Some(expected_impl.as_str())
    );

    let (non_lambda_reference, non_lambda_impl, _) =
        call_site_reference(&dex, CallSiteIdx(2), None).unwrap();
    assert!(non_lambda_impl.is_none());
    assert!(
        non_lambda_reference.contains("impl=none"),
        "{non_lambda_reference}"
    );

    let mut calls = BTreeSet::new();
    let mut lambdas = Vec::new();
    let rendered = pool_reference(
        &dex,
        PoolIndex::CallSite(CallSiteIdx(2)),
        None,
        &mut calls,
        &mut lambdas,
    );
    assert!(rendered.starts_with("call-site=bootstrap="), "{rendered}");
    assert!(!calls.is_empty());
    assert!(lambdas.is_empty());

    let rendered = pool_reference(
        &dex,
        PoolIndex::CallSite(CallSiteIdx(0)),
        None,
        &mut calls,
        &mut lambdas,
    );
    assert!(rendered.contains("impl="));
    assert_eq!(lambdas.len(), 1);
    assert_eq!(lambdas[0].implementation, expected_impl);

    let (changed_reference, _, _) = call_site_reference(&dex, CallSiteIdx(3), None).unwrap();
    assert_ne!(reference, changed_reference);

    dex.call_site_ids.clear();
    let malformed = pool_reference(
        &dex,
        PoolIndex::CallSite(CallSiteIdx(99)),
        None,
        &mut calls,
        &mut lambdas,
    );
    assert_eq!(malformed, "call-site=<malformed>");
}

#[test]
fn payload_and_try_targets_ignore_raw_code_addresses() {
    let (_bytes, dex) = parsed_fixture("dex/test1.dex");
    let mut payloads_a = BTreeMap::new();
    payloads_a.insert(
        6,
        PayloadData::PackedSwitch {
            first_key: 5,
            targets: vec![0, 4],
        },
    );
    let insns_a = vec![
        Instruction {
            addr: 0,
            op: Opcode::Const4,
            size: 1,
            dst: Some(0),
            src: RegList::empty(),
            literal: 7,
            target: None,
            pool_idx: None,
        },
        test_instruction(1, Opcode::PackedSwitch, 3, Some(6)),
        test_instruction(4, Opcode::ReturnVoid, 1, None),
    ];
    let body_a = normalize_body(
        &test_code_item(insns_a, payloads_a, Vec::new(), Vec::new()),
        &dex,
        None,
    );

    let mut payloads_b = BTreeMap::new();
    payloads_b.insert(
        16,
        PayloadData::PackedSwitch {
            first_key: 5,
            targets: vec![10, 14],
        },
    );
    let insns_b = vec![
        Instruction {
            addr: 10,
            op: Opcode::Const4,
            size: 1,
            dst: Some(0),
            src: RegList::empty(),
            literal: 7,
            target: None,
            pool_idx: None,
        },
        test_instruction(11, Opcode::PackedSwitch, 3, Some(16)),
        test_instruction(14, Opcode::ReturnVoid, 1, None),
    ];
    let body_b = normalize_body(
        &test_code_item(insns_b, payloads_b, Vec::new(), Vec::new()),
        &dex,
        None,
    );
    assert_eq!(
        body_a.hash, body_b.hash,
        "{:?} != {:?}",
        body_a.lines, body_b.lines
    );
    assert!(body_a.lines.iter().any(|line| line.contains("target=p0")));
    assert!(
        body_a
            .lines
            .iter()
            .any(|line| line.contains("payload:p0=PackedSwitch first_key=5 targets=i0,i2"))
    );

    let handlers_a = vec![
        CatchHandler {
            catches: vec![TypedCatch {
                exception_type: TypeIdx(3),
                handler_addr: 2,
            }],
            catch_all_addr: Some(4),
        },
        CatchHandler {
            catches: vec![TypedCatch {
                exception_type: TypeIdx(14),
                handler_addr: 4,
            }],
            catch_all_addr: None,
        },
    ];
    let tries_a = vec![
        TryItem {
            start_addr: 0,
            insn_count: 1,
            handler_idx: 0,
        },
        TryItem {
            start_addr: 2,
            insn_count: 1,
            handler_idx: 1,
        },
    ];
    let insns = vec![
        test_instruction(0, Opcode::Nop, 1, None),
        test_instruction(2, Opcode::Nop, 1, None),
        test_instruction(4, Opcode::Nop, 1, None),
    ];
    let try_body_a = normalize_body(
        &test_code_item(insns.clone(), BTreeMap::new(), tries_a, handlers_a.clone()),
        &dex,
        None,
    );
    let handlers_b = vec![handlers_a[1].clone(), handlers_a[0].clone()];
    let tries_b = vec![
        TryItem {
            start_addr: 0,
            insn_count: 1,
            handler_idx: 1,
        },
        TryItem {
            start_addr: 2,
            insn_count: 1,
            handler_idx: 0,
        },
    ];
    let try_body_b = normalize_body(
        &test_code_item(insns, BTreeMap::new(), tries_b, handlers_b),
        &dex,
        None,
    );
    assert_eq!(
        try_body_a.hash, try_body_b.hash,
        "{:?} != {:?}",
        try_body_a.lines, try_body_b.lines
    );
    assert!(
        try_body_a
            .lines
            .iter()
            .any(|line| line.starts_with("handler=catches=["))
    );
    assert!(
        try_body_a
            .lines
            .iter()
            .any(|line| line.starts_with("try=start=i0 end=i1 handler="))
    );
}

#[test]
fn malformed_code_item_is_distinct_from_abstract_method() {
    let (bytes, dex) = parsed_fixture("dex/test1.dex");
    let method_idx = MethodIdx(
        u32::try_from(
            dex.methods
                .iter()
                .position(|method| dex.get_string(method.name_idx).ok() == Some("onCreate"))
                .unwrap(),
        )
        .unwrap(),
    );
    let abstract_method = build_method(
        &dex,
        &bytes,
        method_idx,
        0,
        0,
        None,
        MethodAnnotations::default(),
    )
    .unwrap();
    assert!(abstract_method.body.is_none());

    let malformed = build_method(
        &dex,
        &bytes,
        method_idx,
        0,
        0xFFFF_FF00,
        None,
        MethodAnnotations::default(),
    )
    .unwrap();
    let body = malformed.body.unwrap();
    assert!(body.lines.iter().any(|line| line == "malformed-code-item"));
    let malformed_elsewhere = build_method(
        &dex,
        &bytes,
        method_idx,
        0,
        0xFFFF_FF10,
        None,
        MethodAnnotations::default(),
    )
    .unwrap();
    assert_eq!(body.hash, malformed_elsewhere.body.unwrap().hash);
}

#[test]
fn structural_matches_skip_exactly_matched_classes_and_are_one_to_one() {
    let mut left = DexSemanticModel::default();
    left.classes
        .insert("LA;".to_string(), semantic_class("LA;", "shared-structure"));
    left.classes.insert(
        "LExact;".to_string(),
        semantic_class("LExact;", "shared-structure"),
    );
    let mut right = DexSemanticModel::default();
    right.classes.insert(
        "LExact;".to_string(),
        semantic_class("LExact;", "shared-structure"),
    );
    right
        .classes
        .insert("LC;".to_string(), semantic_class("LC;", "shared-structure"));
    assert_eq!(
        left.structural_matches(&right),
        vec![("LA;".to_string(), "LC;".to_string())]
    );

    let mut left_ambiguous = DexSemanticModel::default();
    left_ambiguous
        .classes
        .insert("LA;".to_string(), semantic_class("LA;", "same"));
    left_ambiguous
        .classes
        .insert("LD;".to_string(), semantic_class("LD;", "same"));
    let mut right_one = DexSemanticModel::default();
    right_one
        .classes
        .insert("LB;".to_string(), semantic_class("LB;", "same"));
    assert_eq!(
        left_ambiguous.structural_matches(&right_one),
        vec![("LA;".to_string(), "LB;".to_string())]
    );
}
