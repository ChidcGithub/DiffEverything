//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use std::collections::HashMap;
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

struct Pool {
    bytes: Vec<u8>,
    count: u16,
}

impl Pool {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            count: 1,
        }
    }

    fn entry(&mut self, tag: u8, payload: &[u8]) -> u16 {
        let index = self.count;
        self.bytes.push(tag);
        self.bytes.extend_from_slice(payload);
        self.count += 1;
        index
    }

    fn wide_entry(&mut self, tag: u8, payload: &[u8]) -> u16 {
        let index = self.count;
        self.bytes.push(tag);
        self.bytes.extend_from_slice(payload);
        self.count += 2;
        index
    }

    fn entry_u16(&mut self, tag: u8, value: u16) -> u16 {
        self.entry(tag, &value.to_be_bytes())
    }

    fn entry_pair(&mut self, tag: u8, first: u16, second: u16) -> u16 {
        let mut payload = Vec::with_capacity(4);
        payload.extend_from_slice(&first.to_be_bytes());
        payload.extend_from_slice(&second.to_be_bytes());
        self.entry(tag, &payload)
    }

    fn utf8(&mut self, text: &str) -> u16 {
        self.utf8_bytes(text.as_bytes())
    }

    fn utf8_bytes(&mut self, bytes: &[u8]) -> u16 {
        let mut payload = Vec::with_capacity(2 + bytes.len());
        payload.extend_from_slice(&u16::try_from(bytes.len()).unwrap().to_be_bytes());
        payload.extend_from_slice(bytes);
        self.entry(1, &payload)
    }

    fn integer(&mut self, value: i32) -> u16 {
        self.entry(3, &value.to_be_bytes())
    }

    fn float(&mut self, bits: u32) -> u16 {
        self.entry(4, &bits.to_be_bytes())
    }

    fn long(&mut self, value: i64) -> u16 {
        self.wide_entry(5, &value.to_be_bytes())
    }

    fn double(&mut self, bits: u64) -> u16 {
        self.wide_entry(6, &bits.to_be_bytes())
    }

    fn class(&mut self, name_index: u16) -> u16 {
        self.entry_u16(7, name_index)
    }

    fn string(&mut self, text_index: u16) -> u16 {
        self.entry_u16(8, text_index)
    }

    fn name_and_type(&mut self, name: u16, descriptor: u16) -> u16 {
        self.entry_pair(12, name, descriptor)
    }

    fn fieldref(&mut self, class: u16, name_and_type: u16) -> u16 {
        self.entry_pair(9, class, name_and_type)
    }

    fn methodref(&mut self, class: u16, name_and_type: u16) -> u16 {
        self.entry_pair(10, class, name_and_type)
    }

    fn interface_methodref(&mut self, class: u16, name_and_type: u16) -> u16 {
        self.entry_pair(11, class, name_and_type)
    }

    fn method_handle(&mut self, kind: u8, reference_index: u16) -> u16 {
        let mut payload = Vec::with_capacity(3);
        payload.push(kind);
        payload.extend_from_slice(&reference_index.to_be_bytes());
        self.entry(15, &payload)
    }

    fn method_type(&mut self, descriptor: u16) -> u16 {
        self.entry_u16(16, descriptor)
    }

    fn dynamic(&mut self, bootstrap: u16, name_and_type: u16) -> u16 {
        self.entry_pair(17, bootstrap, name_and_type)
    }

    fn invoke_dynamic(&mut self, bootstrap: u16, name_and_type: u16) -> u16 {
        self.entry_pair(18, bootstrap, name_and_type)
    }

    fn module(&mut self, name: u16) -> u16 {
        self.entry_u16(19, name)
    }

    fn package(&mut self, name: u16) -> u16 {
        self.entry_u16(20, name)
    }
}

struct ClassFile {
    minor_version: u16,
    major_version: u16,
    access_flags: u16,
    this_class: u16,
    super_class: u16,
    interfaces: Vec<u16>,
    fields: Vec<Vec<u8>>,
    methods: Vec<Vec<u8>>,
    attributes: Vec<(u16, Vec<u8>)>,
}

impl ClassFile {
    fn new(this_class: u16, super_class: u16) -> Self {
        Self {
            minor_version: 0,
            major_version: 52,
            access_flags: 0x0021,
            this_class,
            super_class,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: Vec::new(),
        }
    }

    fn add_attribute(&mut self, pool: &mut Pool, name: &str, payload: Vec<u8>) {
        let name_index = pool.utf8(name);
        self.attributes.push((name_index, payload));
    }

    fn encode(&self, pool: &Pool) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&MAGIC.to_be_bytes());
        out.extend_from_slice(&self.minor_version.to_be_bytes());
        out.extend_from_slice(&self.major_version.to_be_bytes());
        out.extend_from_slice(&pool.count.to_be_bytes());
        out.extend_from_slice(&pool.bytes);
        out.extend_from_slice(&self.access_flags.to_be_bytes());
        out.extend_from_slice(&self.this_class.to_be_bytes());
        out.extend_from_slice(&self.super_class.to_be_bytes());
        out.extend_from_slice(&u16::try_from(self.interfaces.len()).unwrap().to_be_bytes());
        for interface in &self.interfaces {
            out.extend_from_slice(&interface.to_be_bytes());
        }
        out.extend_from_slice(&u16::try_from(self.fields.len()).unwrap().to_be_bytes());
        for field in &self.fields {
            out.extend_from_slice(field);
        }
        out.extend_from_slice(&u16::try_from(self.methods.len()).unwrap().to_be_bytes());
        for method in &self.methods {
            out.extend_from_slice(method);
        }
        out.extend_from_slice(&u16::try_from(self.attributes.len()).unwrap().to_be_bytes());
        for (name, payload) in &self.attributes {
            out.extend_from_slice(&name.to_be_bytes());
            out.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes());
            out.extend_from_slice(payload);
        }
        out
    }
}

fn simple_class(pool: &mut Pool, name: &str, super_name: &str) -> ClassFile {
    let this_utf8 = pool.utf8(name);
    let this_class = pool.class(this_utf8);
    let super_utf8 = pool.utf8(super_name);
    let super_class = pool.class(super_utf8);
    ClassFile::new(this_class, super_class)
}

fn u16_payload(value: u16) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

fn encode_member(
    access_flags: u16,
    name: u16,
    descriptor: u16,
    attributes: &[(u16, Vec<u8>)],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&access_flags.to_be_bytes());
    out.extend_from_slice(&name.to_be_bytes());
    out.extend_from_slice(&descriptor.to_be_bytes());
    out.extend_from_slice(&u16::try_from(attributes.len()).unwrap().to_be_bytes());
    for (name, payload) in attributes {
        out.extend_from_slice(&name.to_be_bytes());
        out.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes());
        out.extend_from_slice(payload);
    }
    out
}

fn code_payload(
    max_stack: u16,
    max_locals: u16,
    code: &[u8],
    exception_table: &[(u16, u16, u16, u16)],
    nested_attributes: &[(u16, Vec<u8>)],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&max_stack.to_be_bytes());
    out.extend_from_slice(&max_locals.to_be_bytes());
    out.extend_from_slice(&u32::try_from(code.len()).unwrap().to_be_bytes());
    out.extend_from_slice(code);
    out.extend_from_slice(&u16::try_from(exception_table.len()).unwrap().to_be_bytes());
    for (start, end, handler, catch_type) in exception_table {
        out.extend_from_slice(&start.to_be_bytes());
        out.extend_from_slice(&end.to_be_bytes());
        out.extend_from_slice(&handler.to_be_bytes());
        out.extend_from_slice(&catch_type.to_be_bytes());
    }
    out.extend_from_slice(
        &u16::try_from(nested_attributes.len())
            .unwrap()
            .to_be_bytes(),
    );
    for (name, payload) in nested_attributes {
        out.extend_from_slice(&name.to_be_bytes());
        out.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes());
        out.extend_from_slice(payload);
    }
    out
}

fn build_layout_class(reverse: bool, extra_entry: bool, use_ldc_w: bool) -> Vec<u8> {
    let mut pool = Pool::new();
    if extra_entry {
        pool.utf8("unused/Layout");
    }
    let mut names = vec![
        "Code",
        "SourceFile",
        "ConstantValue",
        "LineNumberTable",
        "demo/Example",
        "demo/Iface",
        "java/lang/Object",
        "java/lang/String",
        "length",
        "()I",
        "run",
        "hello",
        "value",
        "I",
        "Test.java",
        "Other.java",
    ];
    if reverse {
        names.reverse();
    }
    let mut utf8 = HashMap::new();
    for name in names {
        let index = pool.utf8(name);
        utf8.insert(name, index);
    }

    let class_order: Vec<&str> = if reverse {
        vec![
            "java/lang/String",
            "java/lang/Object",
            "demo/Iface",
            "demo/Example",
        ]
    } else {
        vec![
            "demo/Example",
            "demo/Iface",
            "java/lang/Object",
            "java/lang/String",
        ]
    };
    let mut classes = HashMap::new();
    for name in class_order {
        let index = pool.class(utf8[name]);
        classes.insert(name, index);
    }

    let mut class = ClassFile::new(classes["demo/Example"], classes["java/lang/Object"]);
    class.interfaces.push(classes["demo/Iface"]);

    let constant_value = pool.integer(42);
    class.fields.push(encode_member(
        0x0019,
        utf8["value"],
        utf8["I"],
        &[(utf8["ConstantValue"], u16_payload(constant_value))],
    ));

    let method_ref = {
        let name_and_type = pool.name_and_type(utf8["length"], utf8["()I"]);
        pool.methodref(classes["java/lang/String"], name_and_type)
    };
    let string_index = pool.string(utf8["hello"]);
    let mut code = Vec::new();
    if use_ldc_w {
        code.push(0x13);
        code.extend_from_slice(&string_index.to_be_bytes());
    } else {
        code.push(0x12);
        code.push(u8::try_from(string_index).unwrap());
    }
    code.push(0xb6);
    code.extend_from_slice(&method_ref.to_be_bytes());
    code.push(0xac);
    let line_numbers = vec![0u8, 0, 0, 1];
    let nested = vec![(utf8["LineNumberTable"], line_numbers)];
    let payload = code_payload(1, 0, &code, &[], &nested);
    class.methods.push(encode_member(
        0x0009,
        utf8["run"],
        utf8["()I"],
        &[(utf8["Code"], payload)],
    ));

    let source_index = if reverse {
        utf8["Other.java"]
    } else {
        utf8["Test.java"]
    };
    class
        .attributes
        .push((utf8["SourceFile"], u16_payload(source_index)));
    class.encode(&pool)
}

fn build_extended_class(bootstrap_index: u16, include_bootstrap_attribute: bool) -> Vec<u8> {
    let mut pool = Pool::new();
    let mut class = simple_class(&mut pool, "demo/Extended", "java/lang/Object");
    let code_name = pool.utf8("Code");

    let bootstrap_class = {
        let utf8 = pool.utf8("demo/Bootstrap");
        pool.class(utf8)
    };
    let bootstrap_method_ref = {
        let name = pool.utf8("bsm");
        let descriptor = pool.utf8("()Ljava/lang/Object;");
        let name_and_type = pool.name_and_type(name, descriptor);
        pool.methodref(bootstrap_class, name_and_type)
    };
    let bootstrap_handle = pool.method_handle(6, bootstrap_method_ref);
    let method_type_descriptor = pool.utf8("(I)V");
    let method_type = pool.method_type(method_type_descriptor);

    let (string_index, long_index, double_index) = {
        let arg = pool.utf8("arg");
        let string = pool.string(arg);
        let long = pool.long(7);
        let double = pool.double(0x3ff0_0000_0000_0000);
        (string, long, double)
    };

    let (invoke_dynamic, dynamic, call_descriptor) = {
        let call_name = pool.utf8("call");
        let call_descriptor = pool.utf8("()Ljava/lang/String;");
        let call_name_and_type = pool.name_and_type(call_name, call_descriptor);
        let invoke_dynamic = pool.invoke_dynamic(bootstrap_index, call_name_and_type);
        let dynamic_name = pool.utf8("condy");
        let string_descriptor = pool.utf8("Ljava/lang/String;");
        let dynamic_name_and_type = pool.name_and_type(dynamic_name, string_descriptor);
        let dynamic = pool.dynamic(bootstrap_index, dynamic_name_and_type);
        (invoke_dynamic, dynamic, call_descriptor)
    };

    // Exercise the remaining modern constant-pool tags during validation.
    let field_name = pool.utf8("VALUE");
    let field_descriptor = pool.utf8("Ljava/lang/String;");
    let field_name_and_type = pool.name_and_type(field_name, field_descriptor);
    pool.fieldref(bootstrap_class, field_name_and_type);
    let interface_class = {
        let utf8 = pool.utf8("demo/Iface");
        pool.class(utf8)
    };
    let interface_name = pool.utf8("ping");
    let interface_descriptor = pool.utf8("()V");
    let interface_name_and_type = pool.name_and_type(interface_name, interface_descriptor);
    pool.interface_methodref(interface_class, interface_name_and_type);
    let module_name = pool.utf8("my.module");
    pool.module(module_name);
    let package_name = pool.utf8("my/package");
    pool.package(package_name);

    let mut run_code = vec![0xba];
    run_code.extend_from_slice(&invoke_dynamic.to_be_bytes());
    run_code.extend_from_slice(&[0, 0, 0xb0]);
    let run_payload = code_payload(1, 0, &run_code, &[], &[]);
    class.methods.push(encode_member(
        0x0009,
        pool.utf8("run"),
        call_descriptor,
        &[(code_name, run_payload)],
    ));

    let condy_code = vec![0x12, u8::try_from(dynamic).unwrap(), 0xb0];
    let condy_payload = code_payload(1, 0, &condy_code, &[], &[]);
    class.methods.push(encode_member(
        0x0009,
        pool.utf8("condy"),
        call_descriptor,
        &[(code_name, condy_payload)],
    ));

    if include_bootstrap_attribute {
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.extend_from_slice(&bootstrap_handle.to_be_bytes());
        payload.extend_from_slice(&4u16.to_be_bytes());
        payload.extend_from_slice(&string_index.to_be_bytes());
        payload.extend_from_slice(&long_index.to_be_bytes());
        payload.extend_from_slice(&double_index.to_be_bytes());
        payload.extend_from_slice(&method_type.to_be_bytes());
        class.add_attribute(&mut pool, "BootstrapMethods", payload);
    }
    class.encode(&pool)
}

fn build_metadata_class() -> Vec<u8> {
    let mut pool = Pool::new();
    let mut class = simple_class(&mut pool, "demo/Outer$Inner", "demo/Outer");

    let signature_name = pool.utf8("Signature");
    let field_name = pool.utf8("items");
    let field_descriptor = pool.utf8("Ljava/util/List;");
    let field_signature = pool.utf8("Ljava/util/List<Ljava/lang/String;>;");
    class.fields.push(encode_member(
        0x0002,
        field_name,
        field_descriptor,
        &[(signature_name, u16_payload(field_signature))],
    ));

    let method_name = pool.utf8("work");
    let method_descriptor = pool.utf8("()V");
    let exception_utf8 = pool.utf8("java/lang/Exception");
    let exception_class = pool.class(exception_utf8);
    let mut exceptions_payload = Vec::new();
    exceptions_payload.extend_from_slice(&1u16.to_be_bytes());
    exceptions_payload.extend_from_slice(&exception_class.to_be_bytes());
    class.methods.push(encode_member(
        0x0401,
        method_name,
        method_descriptor,
        &[
            (pool.utf8("Exceptions"), exceptions_payload),
            (signature_name, u16_payload(method_descriptor)),
        ],
    ));

    let class_signature = pool.utf8("<T:Ljava/lang/Object;>Ljava/lang/Object;");
    class.add_attribute(&mut pool, "Signature", u16_payload(class_signature));

    let inner_class = {
        let utf8 = pool.utf8("demo/Outer$Inner");
        pool.class(utf8)
    };
    let outer_class = {
        let utf8 = pool.utf8("demo/Outer");
        pool.class(utf8)
    };
    let inner_simple_name = pool.utf8("Inner");
    let mut inner_classes = Vec::new();
    inner_classes.extend_from_slice(&1u16.to_be_bytes());
    inner_classes.extend_from_slice(&inner_class.to_be_bytes());
    inner_classes.extend_from_slice(&outer_class.to_be_bytes());
    inner_classes.extend_from_slice(&inner_simple_name.to_be_bytes());
    inner_classes.extend_from_slice(&0x0009u16.to_be_bytes());
    class.add_attribute(&mut pool, "InnerClasses", inner_classes);

    let enclosing_method = {
        let make_name = pool.utf8("make");
        let descriptor = pool.utf8("()Ldemo/Outer$Inner;");
        let name_and_type = pool.name_and_type(make_name, descriptor);
        let mut payload = Vec::new();
        payload.extend_from_slice(&outer_class.to_be_bytes());
        payload.extend_from_slice(&name_and_type.to_be_bytes());
        payload
    };
    class.add_attribute(&mut pool, "EnclosingMethod", enclosing_method);
    class.add_attribute(&mut pool, "NestHost", u16_payload(outer_class));

    let other_inner = {
        let utf8 = pool.utf8("demo/Outer$Other");
        pool.class(utf8)
    };
    let mut nest_members = Vec::new();
    nest_members.extend_from_slice(&2u16.to_be_bytes());
    nest_members.extend_from_slice(&other_inner.to_be_bytes());
    nest_members.extend_from_slice(&inner_class.to_be_bytes());
    class.add_attribute(&mut pool, "NestMembers", nest_members);

    let sub_b = {
        let utf8 = pool.utf8("demo/SubB");
        pool.class(utf8)
    };
    let sub_a = {
        let utf8 = pool.utf8("demo/SubA");
        pool.class(utf8)
    };
    let mut permitted = Vec::new();
    permitted.extend_from_slice(&2u16.to_be_bytes());
    permitted.extend_from_slice(&sub_b.to_be_bytes());
    permitted.extend_from_slice(&sub_a.to_be_bytes());
    class.add_attribute(&mut pool, "PermittedSubclasses", permitted);

    let component_x = pool.utf8("x");
    let component_i = pool.utf8("I");
    let component_name = pool.utf8("name");
    let component_string = pool.utf8("Ljava/lang/String;");
    let component_signature = pool.utf8("TT;");
    let mut record = Vec::new();
    record.extend_from_slice(&2u16.to_be_bytes());
    record.extend_from_slice(&component_x.to_be_bytes());
    record.extend_from_slice(&component_i.to_be_bytes());
    record.extend_from_slice(&1u16.to_be_bytes());
    record.extend_from_slice(&signature_name.to_be_bytes());
    record.extend_from_slice(&2u32.to_be_bytes());
    record.extend_from_slice(&component_signature.to_be_bytes());
    record.extend_from_slice(&component_name.to_be_bytes());
    record.extend_from_slice(&component_string.to_be_bytes());
    record.extend_from_slice(&0u16.to_be_bytes());
    class.add_attribute(&mut pool, "Record", record);

    class.encode(&pool)
}

fn build_exception_class(catch_type: Option<&str>) -> Vec<u8> {
    let mut pool = Pool::new();
    let mut class = simple_class(&mut pool, "demo/Handlers", "java/lang/Object");
    let code_name = pool.utf8("Code");
    let catch_index = catch_type.map(|name| {
        let utf8 = pool.utf8(name);
        pool.class(utf8)
    });
    let code = [0x00, 0xb1];
    let entries = [(0, 2, 0, catch_index.unwrap_or(0))];
    let payload = code_payload(0, 0, &code, &entries, &[]);
    class.methods.push(encode_member(
        0x0001,
        pool.utf8("run"),
        pool.utf8("()V"),
        &[(code_name, payload)],
    ));
    class.encode(&pool)
}

fn build_constant_class(int_value: i32, include_wide_values: bool) -> Vec<u8> {
    let mut pool = Pool::new();
    let mut class = simple_class(&mut pool, "demo/Constants", "java/lang/Object");
    let constant_value = pool.utf8("ConstantValue");
    let field_name = pool.utf8("LIMIT");
    let int_descriptor = pool.utf8("I");
    let int_index = pool.integer(int_value);
    class.fields.push(encode_member(
        0x0019,
        field_name,
        int_descriptor,
        &[(constant_value, u16_payload(int_index))],
    ));
    if include_wide_values {
        let long_descriptor = pool.utf8("J");
        let long_index = pool.long(5_000_000_000);
        class.fields.push(encode_member(
            0x0019,
            pool.utf8("BIG"),
            long_descriptor,
            &[(constant_value, u16_payload(long_index))],
        ));
        let float_descriptor = pool.utf8("F");
        let float_index = pool.float(0x3f80_0000);
        class.fields.push(encode_member(
            0x0019,
            pool.utf8("RATIO"),
            float_descriptor,
            &[(constant_value, u16_payload(float_index))],
        ));
        let double_descriptor = pool.utf8("D");
        let double_index = pool.double(0x3ff0_0000_0000_0000);
        class.fields.push(encode_member(
            0x0019,
            pool.utf8("EPSILON"),
            double_descriptor,
            &[(constant_value, u16_payload(double_index))],
        ));
        let string_descriptor = pool.utf8("Ljava/lang/String;");
        let modified_utf8 = [0xc0, 0x80, 0xed, 0xa0, 0xbd, 0xed, 0xb8, 0x80];
        let string_utf8 = pool.utf8_bytes(&modified_utf8);
        let string_index = pool.string(string_utf8);
        class.fields.push(encode_member(
            0x0019,
            pool.utf8("GREETING"),
            string_descriptor,
            &[(constant_value, u16_payload(string_index))],
        ));
    }
    class.encode(&pool)
}

fn build_code_class(code: &[u8]) -> Vec<u8> {
    let mut pool = Pool::new();
    let mut class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
    let code_name = pool.utf8("Code");
    let payload = code_payload(0, 0, code, &[], &[]);
    class.methods.push(encode_member(
        0x0001,
        pool.utf8("run"),
        pool.utf8("()V"),
        &[(code_name, payload)],
    ));
    class.encode(&pool)
}

#[test]
fn parses_class_methods_and_code() {
    let bytes = std::fs::read(fixture("java/Test1.class")).unwrap();
    let value = parse_class(&bytes).unwrap();
    assert_eq!(value["format"], "java-class");
    assert_eq!(value["major_version"], 50);
    assert_eq!(value["class"], "Test");
    assert_eq!(value["super"], "java.lang.Object");
    assert!(value.get("constant_pool_size").is_none());
    let methods = value["methods"].as_array().unwrap();
    assert_eq!(methods.len(), 2);
    let main = methods
        .iter()
        .find(|method| method["name"] == "main")
        .expect("main method");
    assert_eq!(main["code"]["size"], 3);
    assert_eq!(main["code"]["max_stack"], 1);
    assert_eq!(main["code"]["max_locals"], 1);
    assert!(
        main["code"]["exception_table"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn rejects_truncated_class() {
    let bytes = std::fs::read(fixture("java/Test1.class")).unwrap();
    for length in 0..bytes.len() {
        assert!(
            parse_class(&bytes[..length]).is_err(),
            "accepted truncated prefix of {length} bytes"
        );
    }
}

#[test]
fn normalizes_constant_pool_layout_and_debug_metadata() {
    let left = parse_class(&build_layout_class(false, false, false)).unwrap();
    let right = parse_class(&build_layout_class(true, true, false)).unwrap();
    assert_eq!(left, right);
    assert_eq!(left["fields"][0]["name"], "value");
    assert_eq!(left["fields"][0]["constant_value"]["type"], "integer");
    assert_eq!(left["fields"][0]["constant_value"]["value"], 42);
    let method = &left["methods"][0];
    assert_eq!(method["name"], "run");
    assert_eq!(method["code"]["size"], 6);
    assert_eq!(method["code"]["max_stack"], 1);
    assert_eq!(method["code"]["digest"].as_str().unwrap().len(), 16);
}

#[test]
fn normalizes_ldc_and_ldc_w_digests() {
    let narrow = parse_class(&build_layout_class(false, false, false)).unwrap();
    let wide = parse_class(&build_layout_class(false, false, true)).unwrap();
    assert_eq!(
        narrow["methods"][0]["code"]["digest"],
        wide["methods"][0]["code"]["digest"]
    );
    assert_ne!(
        narrow["methods"][0]["code"]["size"],
        wide["methods"][0]["code"]["size"]
    );
}

#[test]
fn parses_extended_constant_pool_and_bootstrap_attributes() {
    let value = parse_class(&build_extended_class(0, true)).unwrap();
    let bootstraps = value["bootstrap_methods"].as_array().unwrap();
    assert_eq!(bootstraps.len(), 1);
    assert_eq!(bootstraps[0]["method"]["type"], "method_handle");
    assert_eq!(bootstraps[0]["method"]["kind"], 6);
    assert_eq!(bootstraps[0]["method"]["target"]["class"], "demo.Bootstrap");
    assert_eq!(bootstraps[0]["method"]["target"]["name"], "bsm");
    let arguments = bootstraps[0]["arguments"].as_array().unwrap();
    assert_eq!(arguments.len(), 4);
    assert_eq!(arguments[0]["type"], "string");
    assert_eq!(arguments[0]["value"], "arg");
    assert_eq!(arguments[1]["type"], "long");
    assert_eq!(arguments[1]["value"], 7);
    assert_eq!(arguments[2]["type"], "double");
    assert_eq!(arguments[2]["bits"], "3ff0000000000000");
    assert_eq!(arguments[3]["type"], "method_type");
    assert_eq!(arguments[3]["descriptor"], "(I)V");

    let methods = value["methods"].as_array().unwrap();
    assert_eq!(methods.len(), 2);
    let run = methods
        .iter()
        .find(|method| method["name"] == "run")
        .expect("run method");
    assert_eq!(run["code"]["size"], 6);
    let condy = methods
        .iter()
        .find(|method| method["name"] == "condy")
        .expect("condy method");
    assert_eq!(condy["code"]["size"], 3);

    assert!(parse_class(&build_extended_class(1, true)).is_err());
    assert!(parse_class(&build_extended_class(0, false)).is_err());
}

#[test]
fn parses_class_and_member_semantic_attributes() {
    let value = parse_class(&build_metadata_class()).unwrap();
    assert_eq!(
        value["signature"],
        "<T:Ljava/lang/Object;>Ljava/lang/Object;"
    );
    let inner = &value["inner_classes"][0];
    assert_eq!(inner["inner_class"], "demo.Outer$Inner");
    assert_eq!(inner["outer_class"], "demo.Outer");
    assert_eq!(inner["inner_name"], "Inner");
    assert_eq!(inner["access_flags"], 9);
    assert_eq!(value["enclosing_method"]["class"], "demo.Outer");
    assert_eq!(value["enclosing_method"]["name"], "make");
    assert_eq!(
        value["enclosing_method"]["descriptor"],
        "()Ldemo/Outer$Inner;"
    );
    assert_eq!(value["nest_host"], "demo.Outer");
    assert_eq!(
        value["nest_members"],
        serde_json::json!(["demo.Outer$Inner", "demo.Outer$Other"])
    );
    assert_eq!(
        value["permitted_subclasses"],
        serde_json::json!(["demo.SubA", "demo.SubB"])
    );
    assert_eq!(value["record_components"].as_array().unwrap().len(), 2);
    assert_eq!(value["record_components"][0]["name"], "x");
    assert_eq!(value["record_components"][0]["descriptor"], "I");
    assert_eq!(value["record_components"][0]["signature"], "TT;");
    assert_eq!(value["record_components"][1]["name"], "name");
    assert!(value["record_components"][1].get("signature").is_none());
    assert_eq!(
        value["fields"][0]["signature"],
        "Ljava/util/List<Ljava/lang/String;>;"
    );
    let method = &value["methods"][0];
    assert_eq!(method["name"], "work");
    assert_eq!(
        method["exceptions"],
        serde_json::json!(["java.lang.Exception"])
    );
    assert_eq!(method["signature"], "()V");
    assert!(method["code"].is_null());
}

#[test]
fn includes_exception_tables_and_constant_values_in_model() {
    let plain = parse_class(&build_exception_class(None)).unwrap();
    let typed = parse_class(&build_exception_class(Some("java/lang/Exception"))).unwrap();
    assert_eq!(
        plain["methods"][0]["code"]["digest"],
        typed["methods"][0]["code"]["digest"]
    );
    assert!(plain["methods"][0]["code"]["exception_table"][0]["catch_type"].is_null());
    assert_eq!(
        typed["methods"][0]["code"]["exception_table"][0]["catch_type"],
        "java.lang.Exception"
    );
    assert_ne!(plain, typed);

    let forty_two = parse_class(&build_constant_class(42, true)).unwrap();
    let forty_three = parse_class(&build_constant_class(43, true)).unwrap();
    assert_eq!(
        forty_two,
        parse_class(&build_constant_class(42, true)).unwrap()
    );
    assert_ne!(forty_two, forty_three);
    let fields = forty_two["fields"].as_array().unwrap();
    let limit = fields
        .iter()
        .find(|field| field["name"] == "LIMIT")
        .unwrap();
    assert_eq!(limit["constant_value"]["value"], 42);
    let big = fields.iter().find(|field| field["name"] == "BIG").unwrap();
    assert_eq!(big["constant_value"]["value"], 5_000_000_000i64);
    let ratio = fields
        .iter()
        .find(|field| field["name"] == "RATIO")
        .unwrap();
    assert_eq!(ratio["constant_value"]["bits"], "3f800000");
    let epsilon = fields
        .iter()
        .find(|field| field["name"] == "EPSILON")
        .unwrap();
    assert_eq!(epsilon["constant_value"]["bits"], "3ff0000000000000");
    let greeting = fields
        .iter()
        .find(|field| field["name"] == "GREETING")
        .unwrap();
    assert_eq!(greeting["constant_value"]["value"], "\0\u{1f600}");
}

#[test]
fn rejects_malformed_constant_pool_entries() {
    // A class header index must resolve to CONSTANT_Class, not CONSTANT_Utf8.
    let mut pool = Pool::new();
    let name_utf8 = pool.utf8("demo/Bad");
    let super_utf8 = pool.utf8("java/lang/Object");
    let super_class = pool.class(super_utf8);
    let bad_header = ClassFile::new(name_utf8, super_class);
    assert!(parse_class(&bad_header.encode(&pool)).is_err());

    // MethodHandle reference_kind must be in 1..=9 and match the target tag.
    let mut pool = Pool::new();
    let class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
    let name = pool.utf8("ping");
    let descriptor = pool.utf8("()V");
    let name_and_type = pool.name_and_type(name, descriptor);
    let owner_utf8 = pool.utf8("demo/Owner");
    let owner = pool.class(owner_utf8);
    let method = pool.methodref(owner, name_and_type);
    pool.method_handle(0, method);
    assert!(parse_class(&class.encode(&pool)).is_err());

    // A long/double constant must consume two constant-pool slots.
    let mut pool = Pool::new();
    let class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
    pool.entry(5, &[0u8; 8]);
    assert!(parse_class(&class.encode(&pool)).is_err());

    // Unknown constant-pool tags are rejected.
    let mut pool = Pool::new();
    let class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
    pool.entry(2, &[]);
    assert!(parse_class(&class.encode(&pool)).is_err());

    // Invalid modified UTF-8 is rejected instead of being silently replaced.
    let mut pool = Pool::new();
    let class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
    pool.utf8_bytes(&[0xc2, 0x20]);
    assert!(parse_class(&class.encode(&pool)).is_err());

    // ConstantValue tags must match the field descriptor.
    let mut pool = Pool::new();
    let mut class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
    let constant_value = pool.utf8("ConstantValue");
    let text_utf8 = pool.utf8("wrong");
    let string_index = pool.string(text_utf8);
    class.fields.push(encode_member(
        0x0019,
        pool.utf8("VALUE"),
        pool.utf8("I"),
        &[(constant_value, u16_payload(string_index))],
    ));
    assert!(parse_class(&class.encode(&pool)).is_err());
}

fn annotation_bytes(type_index: u16, pairs: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&type_index.to_be_bytes());
    out.extend_from_slice(&u16::try_from(pairs.len()).unwrap().to_be_bytes());
    for (name, value) in pairs {
        out.extend_from_slice(&name.to_be_bytes());
        out.extend_from_slice(value);
    }
    out
}

fn element_tag(tag: u8, index: u16) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend_from_slice(&index.to_be_bytes());
    out
}

fn element_enum(type_index: u16, name_index: u16) -> Vec<u8> {
    let mut out = vec![b'e'];
    out.extend_from_slice(&type_index.to_be_bytes());
    out.extend_from_slice(&name_index.to_be_bytes());
    out
}

fn element_annotation(annotation: &[u8]) -> Vec<u8> {
    let mut out = vec![b'@'];
    out.extend_from_slice(annotation);
    out
}

fn element_array(values: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![b'['];
    out.extend_from_slice(&u16::try_from(values.len()).unwrap().to_be_bytes());
    for value in values {
        out.extend_from_slice(value);
    }
    out
}

fn build_annotation_class() -> Vec<u8> {
    let mut pool = Pool::new();
    let mut class = simple_class(&mut pool, "demo/Annotated", "java/lang/Object");
    let marker = pool.utf8("Ldemo/Marker;");
    let nested_type = pool.utf8("Ldemo/Nested;");
    let enum_type = pool.utf8("Ldemo/Color;");
    let string_type = pool.utf8("Ljava/lang/String;");
    let field_marker = pool.utf8("Ldemo/FieldMarker;");
    let param_marker = pool.utf8("Ldemo/ParamMarker;");
    let value_name = pool.utf8("name");
    let count_name = pool.utf8("count");
    let nested_name = pool.utf8("nested");
    let list_name = pool.utf8("list");
    let color_name = pool.utf8("color");
    let clazz_name = pool.utf8("clazz");
    let flag_name = pool.utf8("flag");
    let text_value = pool.utf8("hello");
    let integer = pool.integer(7);
    let nested_integer = pool.integer(1);
    let list_a = pool.integer(3);
    let list_b = pool.integer(4);
    let enum_red = pool.utf8("RED");
    let default_integer = pool.integer(42);
    let param_text = pool.utf8("p");

    let nested_annotation = annotation_bytes(
        nested_type,
        &[(flag_name, element_tag(b'Z', nested_integer))],
    );
    let marker_annotation = annotation_bytes(
        marker,
        &[
            (value_name, element_tag(b's', text_value)),
            (count_name, element_tag(b'I', integer)),
            (nested_name, element_annotation(&nested_annotation)),
            (
                list_name,
                element_array(&[element_tag(b'I', list_a), element_tag(b'I', list_b)]),
            ),
            (color_name, element_enum(enum_type, enum_red)),
            (clazz_name, element_tag(b'c', string_type)),
        ],
    );

    let visible_attr_name = pool.utf8("RuntimeVisibleAnnotations");
    let invisible_attr_name = pool.utf8("RuntimeInvisibleAnnotations");
    let visible_type_attr_name = pool.utf8("RuntimeVisibleTypeAnnotations");
    let visible_param_attr_name = pool.utf8("RuntimeVisibleParameterAnnotations");
    let invisible_param_attr_name = pool.utf8("RuntimeInvisibleParameterAnnotations");
    let default_attr_name = pool.utf8("AnnotationDefault");
    let method_parameters_attr_name = pool.utf8("MethodParameters");
    let code_attr_name = pool.utf8("Code");

    let class_annotation_attr = {
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.extend_from_slice(&marker_annotation);
        (visible_attr_name, payload)
    };
    let class_type_annotation_attr = {
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.push(0x10); // supertype target
        payload.extend_from_slice(&0u16.to_be_bytes()); // supertype index
        payload.push(0); // empty type path
        payload.extend_from_slice(&nested_annotation);
        (visible_type_attr_name, payload)
    };
    class.attributes.push(class_annotation_attr);
    class.attributes.push(class_type_annotation_attr);

    let field_annotation = annotation_bytes(field_marker, &[]);
    let mut field_visible = Vec::new();
    field_visible.extend_from_slice(&1u16.to_be_bytes());
    field_visible.extend_from_slice(&field_annotation);
    class.fields.push(encode_member(
        0x0002,
        pool.utf8("marked"),
        pool.utf8("I"),
        &[(visible_attr_name, field_visible)],
    ));

    let mut code_type_annotations = Vec::new();
    code_type_annotations.extend_from_slice(&1u16.to_be_bytes());
    code_type_annotations.push(0x40); // local variable target
    code_type_annotations.extend_from_slice(&1u16.to_be_bytes());
    code_type_annotations.extend_from_slice(&0u16.to_be_bytes()); // start_pc
    code_type_annotations.extend_from_slice(&1u16.to_be_bytes()); // length
    code_type_annotations.extend_from_slice(&0u16.to_be_bytes()); // index
    code_type_annotations.push(2); // type path length
    code_type_annotations.push(0); // array
    code_type_annotations.push(0);
    code_type_annotations.push(3); // type argument
    code_type_annotations.push(1);
    code_type_annotations.extend_from_slice(&nested_annotation);
    let code_payload_bytes = code_payload(
        0,
        1,
        &[0xb1],
        &[],
        &[(visible_type_attr_name, code_type_annotations)],
    );

    let run_visible = {
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.extend_from_slice(&marker_annotation);
        payload
    };
    let run_visible_param = {
        let param_annotation = annotation_bytes(param_marker, &[]);
        let mut payload = vec![2u8];
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.extend_from_slice(&param_annotation);
        payload.extend_from_slice(&0u16.to_be_bytes());
        payload
    };
    let run_invisible_param = {
        let param_annotation =
            annotation_bytes(param_marker, &[(value_name, element_tag(b's', param_text))]);
        let mut payload = vec![2u8];
        payload.extend_from_slice(&0u16.to_be_bytes());
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.extend_from_slice(&param_annotation);
        payload
    };
    let run_method_parameters = {
        let count_name_index = pool.utf8("count");
        let mut payload = vec![2u8];
        payload.extend_from_slice(&count_name_index.to_be_bytes());
        payload.extend_from_slice(&0x0010u16.to_be_bytes());
        payload.extend_from_slice(&0u16.to_be_bytes()); // anonymous name
        payload.extend_from_slice(&0x1000u16.to_be_bytes());
        payload
    };
    let run_descriptor = pool.utf8("(ILjava/lang/String;)V");
    class.methods.push(encode_member(
        0x0001,
        pool.utf8("run"),
        run_descriptor,
        &[
            (code_attr_name, code_payload_bytes),
            (visible_attr_name, run_visible),
            (visible_param_attr_name, run_visible_param),
            (invisible_param_attr_name, run_invisible_param),
            (method_parameters_attr_name, run_method_parameters),
        ],
    ));

    let default_payload = element_tag(b'I', default_integer);
    let default_descriptor = pool.utf8("()I");
    class.methods.push(encode_member(
        0x0401,
        pool.utf8("value"),
        default_descriptor,
        &[(default_attr_name, default_payload)],
    ));
    let _ = invisible_attr_name;
    class.encode(&pool)
}

fn build_module_class() -> Vec<u8> {
    let mut pool = Pool::new();
    let mut class = simple_class(&mut pool, "module-info", "java/lang/Object");
    class.access_flags = 0x8000;
    let module_name = {
        let utf8 = pool.utf8("demo.module");
        pool.module(utf8)
    };
    let java_base = {
        let utf8 = pool.utf8("java.base");
        pool.module(utf8)
    };
    let version = pool.utf8("1.0");
    let requires_version = pool.utf8("17");
    let api_package = {
        let utf8 = pool.utf8("demo/api");
        pool.package(utf8)
    };
    let internal_package = {
        let utf8 = pool.utf8("demo/internal");
        pool.package(utf8)
    };
    let main_class = {
        let utf8 = pool.utf8("demo/Main");
        pool.class(utf8)
    };
    let module_attr_name = pool.utf8("Module");
    let packages_attr_name = pool.utf8("ModulePackages");
    let main_class_attr_name = pool.utf8("ModuleMainClass");

    let mut module_payload = Vec::new();
    module_payload.extend_from_slice(&module_name.to_be_bytes());
    module_payload.extend_from_slice(&0x0020u16.to_be_bytes());
    module_payload.extend_from_slice(&version.to_be_bytes());
    module_payload.extend_from_slice(&1u16.to_be_bytes());
    module_payload.extend_from_slice(&java_base.to_be_bytes());
    module_payload.extend_from_slice(&0x8000u16.to_be_bytes());
    module_payload.extend_from_slice(&requires_version.to_be_bytes());
    module_payload.extend_from_slice(&1u16.to_be_bytes());
    module_payload.extend_from_slice(&api_package.to_be_bytes());
    module_payload.extend_from_slice(&0x0000u16.to_be_bytes());
    module_payload.extend_from_slice(&1u16.to_be_bytes());
    module_payload.extend_from_slice(&main_class.to_be_bytes());
    module_payload.extend_from_slice(&1u16.to_be_bytes());
    module_payload.extend_from_slice(&internal_package.to_be_bytes());
    module_payload.extend_from_slice(&0x1000u16.to_be_bytes());
    module_payload.extend_from_slice(&0u16.to_be_bytes());
    module_payload.extend_from_slice(&1u16.to_be_bytes());
    module_payload.extend_from_slice(&main_class.to_be_bytes());
    module_payload.extend_from_slice(&1u16.to_be_bytes());
    module_payload.extend_from_slice(&main_class.to_be_bytes());
    module_payload.extend_from_slice(&1u16.to_be_bytes());
    module_payload.extend_from_slice(&main_class.to_be_bytes());
    class.add_attribute(&mut pool, "Module", module_payload);

    let mut packages_payload = Vec::new();
    packages_payload.extend_from_slice(&2u16.to_be_bytes());
    packages_payload.extend_from_slice(&internal_package.to_be_bytes());
    packages_payload.extend_from_slice(&api_package.to_be_bytes());
    class.add_attribute(&mut pool, "ModulePackages", packages_payload);
    class.add_attribute(&mut pool, "ModuleMainClass", u16_payload(main_class));
    let _ = (module_attr_name, packages_attr_name, main_class_attr_name);
    class.encode(&pool)
}

#[test]
fn parses_annotations_type_annotations_defaults_and_method_parameters() {
    let value = parse_class(&build_annotation_class()).unwrap();
    let class_annotations = value["annotations"].as_array().unwrap();
    assert_eq!(class_annotations.len(), 1);
    let marker = &class_annotations[0];
    assert_eq!(marker["visibility"], "runtime_visible");
    assert_eq!(marker["type"], "demo.Marker");
    assert_eq!(marker["descriptor"], "Ldemo/Marker;");
    let elements = marker["elements"].as_array().unwrap();
    let names: Vec<&str> = elements
        .iter()
        .map(|element| element["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["clazz", "color", "count", "list", "name", "nested"]
    );
    assert_eq!(elements[0]["value"]["tag"], "c");
    assert_eq!(elements[0]["value"]["descriptor"], "Ljava/lang/String;");
    assert_eq!(elements[1]["value"]["tag"], "e");
    assert_eq!(elements[1]["value"]["name"], "RED");
    assert_eq!(elements[2]["value"]["tag"], "I");
    assert_eq!(elements[2]["value"]["value"], 7);
    assert_eq!(elements[3]["value"]["tag"], "[");
    assert_eq!(elements[3]["value"]["values"].as_array().unwrap().len(), 2);
    assert_eq!(elements[3]["value"]["values"][0]["value"], 3);
    assert_eq!(elements[4]["value"]["value"], "hello");
    assert_eq!(elements[5]["value"]["tag"], "@");
    assert_eq!(elements[5]["value"]["annotation"]["type"], "demo.Nested");
    assert_eq!(
        elements[5]["value"]["annotation"]["elements"][0]["value"]["value"],
        1
    );
    assert_eq!(value["annotations_digest"].as_str().unwrap().len(), 16);

    let type_annotations = value["type_annotations"].as_array().unwrap();
    assert_eq!(type_annotations.len(), 1);
    assert_eq!(type_annotations[0]["target_type"], 0x10);
    assert_eq!(type_annotations[0]["target_type_name"], "supertype");
    assert_eq!(type_annotations[0]["target"]["supertype_index"], 0);
    assert_eq!(type_annotations[0]["type"], "demo.Nested");

    let field = &value["fields"][0];
    assert_eq!(field["name"], "marked");
    assert_eq!(field["annotations"][0]["type"], "demo.FieldMarker");
    assert!(field["annotations_digest"].is_string());

    let methods = value["methods"].as_array().unwrap();
    let run = methods
        .iter()
        .find(|method| method["name"] == "run")
        .unwrap();
    assert_eq!(run["annotations"][0]["type"], "demo.Marker");
    let code_type_annotations = run["code"]["type_annotations"].as_array().unwrap();
    assert_eq!(code_type_annotations.len(), 1);
    assert_eq!(code_type_annotations[0]["target_type"], 0x40);
    assert_eq!(
        code_type_annotations[0]["target_type_name"],
        "local_variable"
    );
    assert_eq!(
        code_type_annotations[0]["target"]["table"][0]["start_pc"],
        0
    );
    assert_eq!(code_type_annotations[0]["type_path"][0]["kind"], "array");
    assert_eq!(
        code_type_annotations[0]["type_path"][1]["kind"],
        "type_argument"
    );
    assert_eq!(
        code_type_annotations[0]["type_path"][1]["argument_index"],
        1
    );

    let params = run["parameter_annotations"].as_array().unwrap();
    assert_eq!(params.len(), 2);
    assert_eq!(params[0]["parameter"], 0);
    assert_eq!(params[0]["annotations"].as_array().unwrap().len(), 1);
    assert_eq!(params[0]["annotations"][0]["type"], "demo.ParamMarker");
    assert_eq!(params[1]["parameter"], 1);
    assert_eq!(params[1]["annotations"].as_array().unwrap().len(), 1);
    assert_eq!(params[1]["annotations"][0]["type"], "demo.ParamMarker");
    assert!(run["parameter_annotations_digest"].is_string());

    let method_parameters = &run["method_parameters"];
    assert_eq!(method_parameters["count"], 2);
    assert_eq!(method_parameters["matches_descriptor"], true);
    assert_eq!(method_parameters["parameters"][0]["name"], "count");
    assert_eq!(method_parameters["parameters"][0]["final"], true);
    assert_eq!(
        method_parameters["parameters"][1]["name"],
        serde_json::Value::Null
    );
    assert_eq!(method_parameters["parameters"][1]["synthetic"], true);
    assert_eq!(method_parameters["digest"].as_str().unwrap().len(), 16);

    let value_method = methods
        .iter()
        .find(|method| method["name"] == "value")
        .unwrap();
    assert_eq!(value_method["annotation_default"]["tag"], "I");
    assert_eq!(value_method["annotation_default"]["value"], 42);
    assert!(value_method["annotation_default_digest"].is_string());

    assert_eq!(value, parse_class(&build_annotation_class()).unwrap());
}

#[test]
fn parses_module_attributes_with_deterministic_summaries() {
    let value = parse_class(&build_module_class()).unwrap();
    let module = &value["module"];
    assert_eq!(module["name"], "demo.module");
    assert_eq!(module["flags"], 0x0020);
    assert_eq!(module["open"], true);
    assert_eq!(module["version"], "1.0");
    assert_eq!(module["requires"][0]["module"], "java.base");
    assert_eq!(module["requires"][0]["mandated"], true);
    assert_eq!(module["requires"][0]["version"], "17");
    assert_eq!(module["exports"][0]["package"], "demo.api");
    assert_eq!(module["exports"][0]["to"][0], "demo.Main");
    assert_eq!(module["opens"][0]["package"], "demo.internal");
    assert_eq!(module["opens"][0]["synthetic"], true);
    assert_eq!(module["uses"][0], "demo.Main");
    assert_eq!(module["provides"][0]["service"], "demo.Main");
    assert_eq!(module["provides"][0]["with"][0], "demo.Main");
    assert_eq!(module["digest"].as_str().unwrap().len(), 16);
    assert_eq!(
        value["module_packages"],
        serde_json::json!(["demo.api", "demo.internal"])
    );
    assert!(value["module_packages_digest"].is_string());
    assert_eq!(value["module_main_class"], "demo.Main");
}

#[test]
fn rejects_malformed_annotations_modules_and_method_parameters() {
    // Invalid element tag.
    {
        let mut pool = Pool::new();
        let mut class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
        let marker = pool.utf8("Ldemo/Marker;");
        let name = pool.utf8("x");
        let mut pair = vec![b'Q'];
        pair.extend_from_slice(&0u16.to_be_bytes());
        let payload = {
            let mut payload = Vec::new();
            payload.extend_from_slice(&1u16.to_be_bytes());
            payload.extend_from_slice(&annotation_bytes(marker, &[(name, pair)]));
            payload
        };
        class.add_attribute(&mut pool, "RuntimeVisibleAnnotations", payload);
        assert!(parse_class(&class.encode(&pool)).is_err());
    }

    // Annotation nesting depth cap.
    {
        let mut pool = Pool::new();
        let mut class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
        let marker = pool.utf8("Ldemo/Marker;");
        let name = pool.utf8("n");
        let mut current = annotation_bytes(marker, &[]);
        for _ in 0..(MAX_ANNOTATION_DEPTH + 4) {
            current = annotation_bytes(marker, &[(name, element_annotation(&current))]);
        }
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.extend_from_slice(&current);
        class.add_attribute(&mut pool, "RuntimeVisibleAnnotations", payload);
        assert!(parse_class(&class.encode(&pool)).is_err());
    }

    // Annotation array node cap.
    {
        let mut pool = Pool::new();
        let mut class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
        let marker = pool.utf8("Ldemo/Marker;");
        let count = pool.utf8("values");
        let integer = pool.integer(1);
        let mut array = vec![b'['];
        array.extend_from_slice(&(MAX_ANNOTATION_NODES as u16 + 1).to_be_bytes());
        for _ in 0..=MAX_ANNOTATION_NODES {
            array.extend_from_slice(&element_tag(b'I', integer));
        }
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.extend_from_slice(&annotation_bytes(marker, &[(count, array)]));
        class.add_attribute(&mut pool, "RuntimeVisibleAnnotations", payload);
        assert!(parse_class(&class.encode(&pool)).is_err());
    }

    // Invalid type annotation target/path.
    {
        let mut pool = Pool::new();
        let mut class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
        let marker = pool.utf8("Ldemo/Marker;");
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.push(0x7f);
        payload.extend_from_slice(&annotation_bytes(marker, &[]));
        class.add_attribute(&mut pool, "RuntimeVisibleTypeAnnotations", payload);
        assert!(parse_class(&class.encode(&pool)).is_err());
    }
    {
        let mut pool = Pool::new();
        let mut class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
        let marker = pool.utf8("Ldemo/Marker;");
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.push(0x13);
        payload.push(1);
        payload.push(4); // invalid type path kind
        payload.push(0);
        payload.extend_from_slice(&annotation_bytes(marker, &[]));
        class.add_attribute(&mut pool, "RuntimeVisibleTypeAnnotations", payload);
        assert!(parse_class(&class.encode(&pool)).is_err());
    }

    // Malformed MethodParameters length and invalid module references.
    {
        let mut pool = Pool::new();
        let mut class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
        let mut payload = vec![1u8];
        payload.extend_from_slice(&0xffffu16.to_be_bytes());
        class.methods.push(encode_member(
            0x0001,
            pool.utf8("run"),
            pool.utf8("(I)V"),
            &[(pool.utf8("MethodParameters"), payload.clone())],
        ));
        assert!(parse_class(&class.encode(&pool)).is_err());

        let mut pool = Pool::new();
        let mut class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
        let bad_module = pool.utf8("not.a.module");
        let mut payload = Vec::new();
        payload.extend_from_slice(&bad_module.to_be_bytes());
        payload.extend_from_slice(&0u16.to_be_bytes());
        payload.extend_from_slice(&0u16.to_be_bytes());
        for _ in 0..5 {
            payload.extend_from_slice(&0u16.to_be_bytes());
        }
        class.add_attribute(&mut pool, "Module", payload);
        assert!(parse_class(&class.encode(&pool)).is_err());
    }

    // ModulePackages / Module entry count caps.
    {
        let mut pool = Pool::new();
        let mut class = simple_class(&mut pool, "demo/Bad", "java/lang/Object");
        let mut payload = Vec::new();
        payload.extend_from_slice(&(MAX_MODULE_ENTRIES as u16 + 1).to_be_bytes());
        class.add_attribute(&mut pool, "ModulePackages", payload);
        assert!(parse_class(&class.encode(&pool)).is_err());
    }
}

#[test]
fn rejects_malformed_bytecode_and_trailing_data() {
    let valid = build_code_class(&[0xb1]);
    assert!(parse_class(&valid).is_ok());

    let malformed = [
        vec![0x12],                         // truncated ldc operand
        vec![0xcb],                         // invalid opcode
        vec![0xa7, 0x00, 0x05, 0xb1],       // branch target past end of code
        vec![0xb1, 0xaa],                   // truncated tableswitch
        vec![0x12, 0x00, 0xb1],             // ldc index 0 is invalid
        vec![0xba, 0x00, 0x01, 0x00, 0x01], // non-zero invokedynamic reserved bytes
    ];
    for code in malformed {
        assert!(
            parse_class(&build_code_class(&code)).is_err(),
            "accepted malformed bytecode {code:?}"
        );
    }

    let mut trailing = valid;
    trailing.push(0);
    assert!(parse_class(&trailing).is_err());
}
