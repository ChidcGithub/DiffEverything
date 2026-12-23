use serde_json::{Map, Value, json};

const MAGIC: u32 = 0xcafe_babe;
const MAX_BOOTSTRAP_DEPTH: usize = 64;
const MAX_ANNOTATION_DEPTH: usize = 32;
const MAX_ANNOTATION_NODES: usize = 8192;
const MAX_MODULE_ENTRIES: usize = 4096;
const MAX_TYPE_PATH_LENGTH: usize = 256;
const MAX_LOCAL_VARIABLE_TARGETS: usize = 4096;

/// Parse a JVM `.class` file into a deterministic semantic model.
///
/// The model exposes the class hierarchy, fields, methods, access flags,
/// semantic attributes and each method's normalized bytecode digest.
/// Constant-pool layout, debug tables and attribute padding are intentionally
/// not part of the model, so harmless compiler layout changes do not create
/// noise.
pub fn parse_class(bytes: &[u8]) -> Result<Value, String> {
    let mut reader = Reader::new(bytes);
    if reader.u32()? != MAGIC {
        return Err("invalid Java class magic".to_string());
    }
    let minor_version = reader.u16()?;
    let major_version = reader.u16()?;
    let constant_pool_count = reader.u16()? as usize;
    if constant_pool_count == 0 {
        return Err("empty Java constant pool".to_string());
    }
    let constant_pool = read_constant_pool(&mut reader, constant_pool_count)?;
    validate_constant_pool(&constant_pool)?;

    let access_flags = reader.u16()?;
    let this_class = reader.u16()?;
    let super_class = reader.u16()?;
    let class = class_name(&constant_pool, this_class)?;
    let super_name = if super_class == 0 {
        None
    } else {
        Some(class_name(&constant_pool, super_class)?)
    };
    let interface_count = reader.u16()?;
    let mut interfaces = Vec::with_capacity(interface_count as usize);
    for _ in 0..interface_count {
        interfaces.push(Value::String(class_name(&constant_pool, reader.u16()?)?));
    }

    let field_count = reader.u16()?;
    let mut fields = Vec::with_capacity(field_count as usize);
    for _ in 0..field_count {
        let access = reader.u16()?;
        let name = cp_utf8(&constant_pool, reader.u16()?)?;
        let descriptor = cp_utf8(&constant_pool, reader.u16()?)?;
        if name.is_empty() {
            return Err("empty Java field name".to_string());
        }
        validate_field_descriptor(&descriptor)?;
        let attribute_count = reader.u16()?;
        let mut constant_value = None;
        let mut signature = None;
        let mut annotations = Vec::new();
        let mut type_annotations = Vec::new();
        for _ in 0..attribute_count {
            let (attribute_name, payload) = read_attribute(&mut reader, &constant_pool)?;
            match attribute_name.as_str() {
                "ConstantValue" => {
                    let mut attr = Reader::new(payload);
                    let value_index = attr.u16()?;
                    ensure_exhausted(&attr, "ConstantValue")?;
                    constant_value = Some(constant_value_json(
                        &constant_pool,
                        value_index,
                        &descriptor,
                    )?);
                }
                "Signature" => {
                    let mut attr = Reader::new(payload);
                    let signature_index = attr.u16()?;
                    ensure_exhausted(&attr, "Signature")?;
                    signature = Some(cp_utf8(&constant_pool, signature_index)?);
                }
                "RuntimeVisibleAnnotations" => {
                    annotations.extend(parse_annotations_attribute(
                        payload,
                        &constant_pool,
                        "runtime_visible",
                        "RuntimeVisibleAnnotations",
                    )?);
                }
                "RuntimeInvisibleAnnotations" => {
                    annotations.extend(parse_annotations_attribute(
                        payload,
                        &constant_pool,
                        "runtime_invisible",
                        "RuntimeInvisibleAnnotations",
                    )?);
                }
                "RuntimeVisibleTypeAnnotations" => {
                    type_annotations.extend(parse_type_annotations_attribute(
                        payload,
                        &constant_pool,
                        "runtime_visible",
                        "RuntimeVisibleTypeAnnotations",
                    )?);
                }
                "RuntimeInvisibleTypeAnnotations" => {
                    type_annotations.extend(parse_type_annotations_attribute(
                        payload,
                        &constant_pool,
                        "runtime_invisible",
                        "RuntimeInvisibleTypeAnnotations",
                    )?);
                }
                _ => {}
            }
        }
        sort_json_values(&mut annotations);
        sort_json_values(&mut type_annotations);
        let mut field = Map::new();
        field.insert("name".to_string(), Value::String(name));
        field.insert("descriptor".to_string(), Value::String(descriptor));
        field.insert("access_flags".to_string(), Value::from(access));
        if let Some(value) = constant_value {
            field.insert("constant_value".to_string(), value);
        }
        if let Some(signature) = signature {
            field.insert("signature".to_string(), Value::String(signature));
        }
        insert_annotation_fields(&mut field, annotations, type_annotations);
        fields.push(Value::Object(field));
    }

    let method_count = reader.u16()?;
    let mut method_data = Vec::with_capacity(method_count as usize);
    for _ in 0..method_count {
        let access = reader.u16()?;
        let name = cp_utf8(&constant_pool, reader.u16()?)?;
        let descriptor = cp_utf8(&constant_pool, reader.u16()?)?;
        if name.is_empty() {
            return Err("empty Java method name".to_string());
        }
        validate_method_descriptor(&descriptor)?;
        let attribute_count = reader.u16()?;
        let mut code = None;
        let mut exceptions = Vec::new();
        let mut signature = None;
        let mut annotations = Vec::new();
        let mut type_annotations = Vec::new();
        let mut parameter_annotations: std::collections::BTreeMap<usize, Vec<Value>> =
            std::collections::BTreeMap::new();
        let mut annotation_default = None;
        let mut method_parameters = None;
        for _ in 0..attribute_count {
            let (attribute_name, payload) = read_attribute(&mut reader, &constant_pool)?;
            match attribute_name.as_str() {
                "Code" => {
                    if code.is_some() {
                        return Err("duplicate Java Code attribute".to_string());
                    }
                    code = Some(parse_code_attribute(payload, &constant_pool)?);
                }
                "Exceptions" => {
                    let mut attr = Reader::new(payload);
                    let count = attr.u16()?;
                    let mut names = Vec::with_capacity(count as usize);
                    for _ in 0..count {
                        names.push(class_name(&constant_pool, attr.u16()?)?);
                    }
                    ensure_exhausted(&attr, "Exceptions")?;
                    exceptions = names;
                }
                "Signature" => {
                    let mut attr = Reader::new(payload);
                    let signature_index = attr.u16()?;
                    ensure_exhausted(&attr, "Signature")?;
                    signature = Some(cp_utf8(&constant_pool, signature_index)?);
                }
                "RuntimeVisibleAnnotations" => {
                    annotations.extend(parse_annotations_attribute(
                        payload,
                        &constant_pool,
                        "runtime_visible",
                        "RuntimeVisibleAnnotations",
                    )?);
                }
                "RuntimeInvisibleAnnotations" => {
                    annotations.extend(parse_annotations_attribute(
                        payload,
                        &constant_pool,
                        "runtime_invisible",
                        "RuntimeInvisibleAnnotations",
                    )?);
                }
                "RuntimeVisibleTypeAnnotations" => {
                    type_annotations.extend(parse_type_annotations_attribute(
                        payload,
                        &constant_pool,
                        "runtime_visible",
                        "RuntimeVisibleTypeAnnotations",
                    )?);
                }
                "RuntimeInvisibleTypeAnnotations" => {
                    type_annotations.extend(parse_type_annotations_attribute(
                        payload,
                        &constant_pool,
                        "runtime_invisible",
                        "RuntimeInvisibleTypeAnnotations",
                    )?);
                }
                "RuntimeVisibleParameterAnnotations" => {
                    let entries = parse_parameter_annotations_attribute(
                        payload,
                        &constant_pool,
                        "runtime_visible",
                        "RuntimeVisibleParameterAnnotations",
                    )?;
                    merge_parameter_annotations(&mut parameter_annotations, entries);
                }
                "RuntimeInvisibleParameterAnnotations" => {
                    let entries = parse_parameter_annotations_attribute(
                        payload,
                        &constant_pool,
                        "runtime_invisible",
                        "RuntimeInvisibleParameterAnnotations",
                    )?;
                    merge_parameter_annotations(&mut parameter_annotations, entries);
                }
                "AnnotationDefault" => {
                    if annotation_default.is_some() {
                        return Err("duplicate Java AnnotationDefault attribute".to_string());
                    }
                    let mut attr = Reader::new(payload);
                    let mut nodes = 0usize;
                    annotation_default = Some(parse_element_value(
                        &mut attr,
                        &constant_pool,
                        0,
                        &mut nodes,
                    )?);
                    ensure_exhausted(&attr, "AnnotationDefault")?;
                }
                "MethodParameters" => {
                    if method_parameters.is_some() {
                        return Err("duplicate Java MethodParameters attribute".to_string());
                    }
                    method_parameters = Some(parse_method_parameters(
                        payload,
                        &constant_pool,
                        &descriptor,
                    )?);
                }
                _ => {}
            }
        }
        sort_json_values(&mut annotations);
        sort_json_values(&mut type_annotations);
        let mut parameter_annotations_value = Vec::new();
        for (parameter, mut entries) in parameter_annotations {
            sort_json_values(&mut entries);
            parameter_annotations_value.push(json!({
                "parameter": parameter,
                "annotations": entries,
            }));
        }
        method_data.push(MethodData {
            access_flags: access,
            name,
            descriptor,
            code,
            exceptions,
            signature,
            annotations,
            type_annotations,
            parameter_annotations: parameter_annotations_value,
            annotation_default,
            method_parameters,
        });
    }

    let class_attribute_count = reader.u16()?;
    let mut class_signature = None;
    let mut inner_classes = None;
    let mut enclosing_method = None;
    let mut nest_host = None;
    let mut nest_members = None;
    let mut permitted_subclasses = None;
    let mut record_components = None;
    let mut bootstrap_methods = None;
    let mut class_annotations = Vec::new();
    let mut class_type_annotations = Vec::new();
    let mut module_value = None;
    let mut module_packages = None;
    let mut module_main_class = None;
    for _ in 0..class_attribute_count {
        let (attribute_name, payload) = read_attribute(&mut reader, &constant_pool)?;
        match attribute_name.as_str() {
            "Signature" => {
                let mut attr = Reader::new(payload);
                let signature_index = attr.u16()?;
                ensure_exhausted(&attr, "Signature")?;
                class_signature = Some(cp_utf8(&constant_pool, signature_index)?);
            }
            "RuntimeVisibleAnnotations" => {
                class_annotations.extend(parse_annotations_attribute(
                    payload,
                    &constant_pool,
                    "runtime_visible",
                    "RuntimeVisibleAnnotations",
                )?);
            }
            "RuntimeInvisibleAnnotations" => {
                class_annotations.extend(parse_annotations_attribute(
                    payload,
                    &constant_pool,
                    "runtime_invisible",
                    "RuntimeInvisibleAnnotations",
                )?);
            }
            "RuntimeVisibleTypeAnnotations" => {
                class_type_annotations.extend(parse_type_annotations_attribute(
                    payload,
                    &constant_pool,
                    "runtime_visible",
                    "RuntimeVisibleTypeAnnotations",
                )?);
            }
            "RuntimeInvisibleTypeAnnotations" => {
                class_type_annotations.extend(parse_type_annotations_attribute(
                    payload,
                    &constant_pool,
                    "runtime_invisible",
                    "RuntimeInvisibleTypeAnnotations",
                )?);
            }
            "Module" => {
                if module_value.is_some() {
                    return Err("duplicate Java Module attribute".to_string());
                }
                module_value = Some(parse_module_attribute(payload, &constant_pool)?);
            }
            "ModulePackages" => {
                if module_packages.is_some() {
                    return Err("duplicate Java ModulePackages attribute".to_string());
                }
                module_packages = Some(parse_module_packages(payload, &constant_pool)?);
            }
            "ModuleMainClass" => {
                if module_main_class.is_some() {
                    return Err("duplicate Java ModuleMainClass attribute".to_string());
                }
                let mut attr = Reader::new(payload);
                let main_index = attr.u16()?;
                ensure_exhausted(&attr, "ModuleMainClass")?;
                module_main_class = Some(class_name(&constant_pool, main_index)?);
            }
            "InnerClasses" => {
                inner_classes = Some(parse_inner_classes(payload, &constant_pool)?);
            }
            "EnclosingMethod" => {
                enclosing_method = Some(parse_enclosing_method(payload, &constant_pool)?);
            }
            "NestHost" => {
                let mut attr = Reader::new(payload);
                let host_index = attr.u16()?;
                ensure_exhausted(&attr, "NestHost")?;
                nest_host = Some(class_name(&constant_pool, host_index)?);
            }
            "NestMembers" => {
                nest_members = Some(parse_class_list(payload, &constant_pool, "NestMembers")?);
            }
            "PermittedSubclasses" => {
                permitted_subclasses = Some(parse_class_list(
                    payload,
                    &constant_pool,
                    "PermittedSubclasses",
                )?);
            }
            "Record" => {
                record_components = Some(parse_record_attribute(payload, &constant_pool)?);
            }
            "BootstrapMethods" => {
                bootstrap_methods = Some(parse_bootstrap_methods(payload, &constant_pool)?);
            }
            _ => {}
        }
    }
    if reader.position != bytes.len() {
        return Err("trailing bytes after Java class".to_string());
    }

    let has_bootstrap_methods = bootstrap_methods.is_some();
    let bootstrap_methods_raw = bootstrap_methods.unwrap_or_default();
    for entry in constant_pool.iter().flatten() {
        if let CpEntry::Dynamic {
            bootstrap_method_attr_index,
            ..
        }
        | CpEntry::InvokeDynamic {
            bootstrap_method_attr_index,
            ..
        } = entry
            && usize::from(*bootstrap_method_attr_index) >= bootstrap_methods_raw.len()
        {
            return Err(format!(
                "invalid Java bootstrap method index {}",
                bootstrap_method_attr_index
            ));
        }
    }

    let resolver = ConstantResolver::new(&constant_pool, &bootstrap_methods_raw);
    let mut bootstrap_values = Vec::with_capacity(bootstrap_methods_raw.len());
    for bootstrap in &bootstrap_methods_raw {
        let method = resolver.resolve(bootstrap.method_ref)?;
        let mut arguments = Vec::with_capacity(bootstrap.arguments.len());
        for &argument in &bootstrap.arguments {
            arguments.push(resolver.resolve(argument)?);
        }
        let value = json!({
            "method": method,
            "arguments": arguments,
        });
        let key = serde_json::to_string(&value).map_err(|error| error.to_string())?;
        bootstrap_values.push((key, value));
    }
    bootstrap_values.sort_by(|left, right| left.0.cmp(&right.0));
    let bootstrap_values: Vec<Value> = bootstrap_values
        .into_iter()
        .map(|(_, value)| value)
        .collect();

    let mut methods = Vec::with_capacity(method_data.len());
    for method in method_data {
        let code_value = match &method.code {
            Some(code_data) => {
                let digest =
                    normalized_code_digest(&code_data.bytecode, &constant_pool, &resolver)?;
                let mut exception_table = Vec::with_capacity(code_data.exception_table.len());
                for entry in &code_data.exception_table {
                    let catch_type = if entry.catch_type == 0 {
                        Value::Null
                    } else {
                        Value::String(class_name(&constant_pool, entry.catch_type)?)
                    };
                    exception_table.push(json!({
                        "start_pc": entry.start_pc,
                        "end_pc": entry.end_pc,
                        "handler_pc": entry.handler_pc,
                        "catch_type": catch_type,
                    }));
                }
                let mut code_object = Map::new();
                code_object.insert("size".to_string(), Value::from(code_data.bytecode.len()));
                code_object.insert(
                    "digest".to_string(),
                    Value::String(format!("{:016x}", digest)),
                );
                code_object.insert("max_stack".to_string(), Value::from(code_data.max_stack));
                code_object.insert("max_locals".to_string(), Value::from(code_data.max_locals));
                code_object.insert("exception_table".to_string(), Value::Array(exception_table));
                if !code_data.type_annotations.is_empty() {
                    code_object.insert(
                        "type_annotations_digest".to_string(),
                        Value::String(canonical_digest(&Value::Array(
                            code_data.type_annotations.clone(),
                        ))),
                    );
                    code_object.insert(
                        "type_annotations".to_string(),
                        Value::Array(code_data.type_annotations.clone()),
                    );
                }
                Value::Object(code_object)
            }
            None => Value::Null,
        };
        let mut object = Map::new();
        object.insert("name".to_string(), Value::String(method.name));
        object.insert("descriptor".to_string(), Value::String(method.descriptor));
        object.insert("access_flags".to_string(), Value::from(method.access_flags));
        object.insert("code".to_string(), code_value);
        if !method.exceptions.is_empty() {
            object.insert(
                "exceptions".to_string(),
                Value::Array(method.exceptions.into_iter().map(Value::String).collect()),
            );
        }
        if let Some(signature) = method.signature {
            object.insert("signature".to_string(), Value::String(signature));
        }
        insert_annotation_fields(&mut object, method.annotations, method.type_annotations);
        if !method.parameter_annotations.is_empty() {
            object.insert(
                "parameter_annotations_digest".to_string(),
                Value::String(canonical_digest(&Value::Array(
                    method.parameter_annotations.clone(),
                ))),
            );
            object.insert(
                "parameter_annotations".to_string(),
                Value::Array(method.parameter_annotations),
            );
        }
        if let Some(annotation_default) = method.annotation_default {
            object.insert(
                "annotation_default_digest".to_string(),
                Value::String(canonical_digest(&annotation_default)),
            );
            object.insert("annotation_default".to_string(), annotation_default);
        }
        if let Some(method_parameters) = method.method_parameters {
            object.insert("method_parameters".to_string(), method_parameters);
        }
        methods.push(Value::Object(object));
    }

    fields.sort_by(|left, right| {
        left["name"].as_str().cmp(&right["name"].as_str()).then(
            left["descriptor"]
                .as_str()
                .cmp(&right["descriptor"].as_str()),
        )
    });
    methods.sort_by(|left, right| {
        left["name"].as_str().cmp(&right["name"].as_str()).then(
            left["descriptor"]
                .as_str()
                .cmp(&right["descriptor"].as_str()),
        )
    });

    let mut root = Map::new();
    root.insert("format".to_string(), Value::String("java-class".into()));
    root.insert("minor_version".to_string(), Value::from(minor_version));
    root.insert("major_version".to_string(), Value::from(major_version));
    root.insert("access_flags".to_string(), Value::from(access_flags));
    root.insert("class".to_string(), Value::String(class));
    root.insert(
        "super".to_string(),
        super_name.map(Value::String).unwrap_or(Value::Null),
    );
    root.insert("interfaces".to_string(), Value::Array(interfaces));
    root.insert("fields".to_string(), Value::Array(fields));
    root.insert("methods".to_string(), Value::Array(methods));
    if let Some(signature) = class_signature {
        root.insert("signature".to_string(), Value::String(signature));
    }
    if let Some(inner_classes) = inner_classes {
        root.insert("inner_classes".to_string(), Value::Array(inner_classes));
    }
    if let Some(enclosing_method) = enclosing_method {
        root.insert("enclosing_method".to_string(), enclosing_method);
    }
    if let Some(nest_host) = nest_host {
        root.insert("nest_host".to_string(), Value::String(nest_host));
    }
    if let Some(nest_members) = nest_members {
        root.insert(
            "nest_members".to_string(),
            Value::Array(nest_members.into_iter().map(Value::String).collect()),
        );
    }
    if let Some(permitted_subclasses) = permitted_subclasses {
        root.insert(
            "permitted_subclasses".to_string(),
            Value::Array(
                permitted_subclasses
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }
    if let Some(record_components) = record_components {
        root.insert(
            "record_components".to_string(),
            Value::Array(record_components),
        );
    }
    if has_bootstrap_methods {
        root.insert(
            "bootstrap_methods".to_string(),
            Value::Array(bootstrap_values),
        );
    }
    sort_json_values(&mut class_annotations);
    sort_json_values(&mut class_type_annotations);
    insert_annotation_fields(&mut root, class_annotations, class_type_annotations);
    if let Some(module_value) = module_value {
        root.insert("module".to_string(), module_value);
    }
    if let Some(module_packages) = module_packages {
        let package_values: Vec<Value> = module_packages.into_iter().map(Value::String).collect();
        root.insert(
            "module_packages_digest".to_string(),
            Value::String(canonical_digest(&Value::Array(package_values.clone()))),
        );
        root.insert("module_packages".to_string(), Value::Array(package_values));
    }
    if let Some(module_main_class) = module_main_class {
        root.insert(
            "module_main_class".to_string(),
            Value::String(module_main_class),
        );
    }
    Ok(Value::Object(root))
}

fn read_constant_pool(
    reader: &mut Reader<'_>,
    constant_pool_count: usize,
) -> Result<Vec<Option<CpEntry>>, String> {
    let mut constant_pool = vec![None; constant_pool_count];
    let mut index = 1;
    while index < constant_pool_count {
        let tag = reader.u8()?;
        let entry = match tag {
            1 => {
                let length = reader.u16()? as usize;
                let text = decode_modified_utf8(reader.bytes(length)?)?;
                CpEntry::Utf8(text)
            }
            3 => CpEntry::Integer(reader.u32()? as i32),
            4 => CpEntry::Float(reader.u32()?),
            5 => CpEntry::Long(reader.u64()? as i64),
            6 => CpEntry::Double(reader.u64()?),
            7 => CpEntry::Class(reader.u16()?),
            8 => CpEntry::String(reader.u16()?),
            9 => CpEntry::Fieldref {
                class_index: reader.u16()?,
                name_and_type_index: reader.u16()?,
            },
            10 => CpEntry::Methodref {
                class_index: reader.u16()?,
                name_and_type_index: reader.u16()?,
            },
            11 => CpEntry::InterfaceMethodref {
                class_index: reader.u16()?,
                name_and_type_index: reader.u16()?,
            },
            12 => CpEntry::NameAndType {
                name_index: reader.u16()?,
                descriptor_index: reader.u16()?,
            },
            15 => CpEntry::MethodHandle {
                reference_kind: reader.u8()?,
                reference_index: reader.u16()?,
            },
            16 => CpEntry::MethodType {
                descriptor_index: reader.u16()?,
            },
            17 => CpEntry::Dynamic {
                bootstrap_method_attr_index: reader.u16()?,
                name_and_type_index: reader.u16()?,
            },
            18 => CpEntry::InvokeDynamic {
                bootstrap_method_attr_index: reader.u16()?,
                name_and_type_index: reader.u16()?,
            },
            19 => CpEntry::Module {
                name_index: reader.u16()?,
            },
            20 => CpEntry::Package {
                name_index: reader.u16()?,
            },
            other => return Err(format!("unsupported Java constant pool tag {other}")),
        };
        let wide = matches!(entry, CpEntry::Long(_) | CpEntry::Double(_));
        constant_pool[index] = Some(entry);
        if wide {
            if index + 1 >= constant_pool_count {
                return Err("Java long/double constant does not have a following slot".to_string());
            }
            index += 1;
        }
        index += 1;
    }
    Ok(constant_pool)
}

fn validate_constant_pool(pool: &[Option<CpEntry>]) -> Result<(), String> {
    for (index, entry) in pool.iter().enumerate() {
        let Some(entry) = entry else {
            continue;
        };
        match entry {
            CpEntry::Utf8(_)
            | CpEntry::Integer(_)
            | CpEntry::Float(_)
            | CpEntry::Long(_)
            | CpEntry::Double(_) => {}
            CpEntry::Class(name_index) => {
                let name = cp_utf8(pool, *name_index)?;
                if name.is_empty() {
                    return Err(format!("empty Java class name in constant #{index}"));
                }
            }
            CpEntry::String(text_index) => {
                cp_utf8(pool, *text_index)?;
            }
            CpEntry::Fieldref {
                class_index,
                name_and_type_index,
            } => {
                class_internal_name(pool, *class_index)?;
                let (name, descriptor) = name_and_type(pool, *name_and_type_index)?;
                if name.is_empty() || name == "<init>" || name == "<clinit>" {
                    return Err(format!("invalid Java field name in constant #{index}"));
                }
                validate_field_descriptor(&descriptor)?;
            }
            CpEntry::Methodref {
                class_index,
                name_and_type_index,
            }
            | CpEntry::InterfaceMethodref {
                class_index,
                name_and_type_index,
            } => {
                class_internal_name(pool, *class_index)?;
                let (name, descriptor) = name_and_type(pool, *name_and_type_index)?;
                if name.is_empty() {
                    return Err(format!("invalid Java method name in constant #{index}"));
                }
                validate_method_descriptor(&descriptor)?;
            }
            CpEntry::NameAndType {
                name_index,
                descriptor_index,
            } => {
                let name = cp_utf8(pool, *name_index)?;
                if name.is_empty() {
                    return Err(format!("empty Java name in constant #{index}"));
                }
                let descriptor = cp_utf8(pool, *descriptor_index)?;
                if validate_field_descriptor(&descriptor).is_err()
                    && validate_method_descriptor(&descriptor).is_err()
                {
                    return Err(format!("invalid Java descriptor in constant #{index}"));
                }
            }
            CpEntry::MethodHandle {
                reference_kind,
                reference_index,
            } => {
                let target = cp_entry(pool, *reference_index)?;
                let valid_target = match reference_kind {
                    1..=4 => matches!(target, CpEntry::Fieldref { .. }),
                    5 | 8 => matches!(target, CpEntry::Methodref { .. }),
                    6 | 7 => matches!(
                        target,
                        CpEntry::Methodref { .. } | CpEntry::InterfaceMethodref { .. }
                    ),
                    9 => matches!(target, CpEntry::InterfaceMethodref { .. }),
                    _ => false,
                };
                if !valid_target {
                    return Err(format!("invalid Java MethodHandle constant #{index}"));
                }
            }
            CpEntry::MethodType { descriptor_index } => {
                let descriptor = cp_utf8(pool, *descriptor_index)?;
                validate_method_descriptor(&descriptor)?;
            }
            CpEntry::Dynamic {
                name_and_type_index,
                ..
            } => {
                let (name, descriptor) = name_and_type(pool, *name_and_type_index)?;
                if name.is_empty() || name == "<init>" || name == "<clinit>" {
                    return Err(format!("invalid Java dynamic constant name #{index}"));
                }
                validate_field_descriptor(&descriptor)?;
            }
            CpEntry::InvokeDynamic {
                name_and_type_index,
                ..
            } => {
                let (name, descriptor) = name_and_type(pool, *name_and_type_index)?;
                if name.is_empty() || name == "<init>" || name == "<clinit>" {
                    return Err(format!("invalid Java invokedynamic name #{index}"));
                }
                validate_method_descriptor(&descriptor)?;
            }
            CpEntry::Module { name_index } | CpEntry::Package { name_index } => {
                if cp_utf8(pool, *name_index)?.is_empty() {
                    return Err(format!(
                        "empty Java module/package name in constant #{index}"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn canonical_digest(value: &Value) -> String {
    let serialized = serde_json::to_string(value).unwrap_or_default();
    format!("{:016x}", fnv1a64(serialized.as_bytes()))
}

fn insert_annotation_fields(
    map: &mut Map<String, Value>,
    annotations: Vec<Value>,
    type_annotations: Vec<Value>,
) {
    if !annotations.is_empty() {
        map.insert(
            "annotations_digest".to_string(),
            Value::String(canonical_digest(&Value::Array(annotations.clone()))),
        );
        map.insert("annotations".to_string(), Value::Array(annotations));
    }
    if !type_annotations.is_empty() {
        map.insert(
            "type_annotations_digest".to_string(),
            Value::String(canonical_digest(&Value::Array(type_annotations.clone()))),
        );
        map.insert(
            "type_annotations".to_string(),
            Value::Array(type_annotations),
        );
    }
}

fn descriptor_class_name(descriptor: &str) -> Option<String> {
    let inner = descriptor.strip_prefix('L')?.strip_suffix(';')?;
    if inner.is_empty() || inner.contains('.') || inner.contains('[') || inner.contains(';') {
        return None;
    }
    Some(inner.replace('/', "."))
}

fn parse_annotations_attribute(
    payload: &[u8],
    pool: &[Option<CpEntry>],
    visibility: &str,
    attribute: &str,
) -> Result<Vec<Value>, String> {
    let mut reader = Reader::new(payload);
    let count = reader.u16()? as usize;
    if count > MAX_ANNOTATION_NODES {
        return Err(format!("Java {attribute} annotation limit exceeded"));
    }
    let mut nodes = 0usize;
    let mut annotations = Vec::with_capacity(count);
    for _ in 0..count {
        let mut object = match parse_annotation(&mut reader, pool, 0, &mut nodes)? {
            Value::Object(object) => object,
            _ => return Err("internal Java annotation shape error".to_string()),
        };
        object.insert(
            "visibility".to_string(),
            Value::String(visibility.to_string()),
        );
        annotations.push(Value::Object(object));
    }
    ensure_exhausted(&reader, attribute)?;
    sort_json_values(&mut annotations);
    Ok(annotations)
}

fn parse_annotation(
    reader: &mut Reader<'_>,
    pool: &[Option<CpEntry>],
    depth: usize,
    nodes: &mut usize,
) -> Result<Value, String> {
    if depth > MAX_ANNOTATION_DEPTH {
        return Err("Java annotation nesting too deep".to_string());
    }
    *nodes = nodes
        .checked_add(1)
        .ok_or_else(|| "Java annotation node count overflow".to_string())?;
    if *nodes > MAX_ANNOTATION_NODES {
        return Err("Java annotation limit exceeded".to_string());
    }
    let type_index = reader.u16()?;
    let descriptor = cp_utf8(pool, type_index)?;
    validate_field_descriptor(&descriptor)?;
    let type_name = descriptor_class_name(&descriptor)
        .ok_or_else(|| "invalid Java annotation type descriptor".to_string())?;
    let pair_count = reader.u16()? as usize;
    if pair_count > MAX_ANNOTATION_NODES {
        return Err("Java annotation element limit exceeded".to_string());
    }
    let mut elements = Vec::with_capacity(pair_count.min(MAX_ANNOTATION_NODES));
    for _ in 0..pair_count {
        *nodes = nodes
            .checked_add(1)
            .ok_or_else(|| "Java annotation node count overflow".to_string())?;
        if *nodes > MAX_ANNOTATION_NODES {
            return Err("Java annotation limit exceeded".to_string());
        }
        let name = cp_utf8(pool, reader.u16()?)?;
        if name.is_empty() {
            return Err("empty Java annotation element name".to_string());
        }
        let value = parse_element_value(reader, pool, depth + 1, nodes)?;
        elements.push(json!({"name": name, "value": value}));
    }
    elements.sort_by(|left, right| {
        left["name"]
            .as_str()
            .cmp(&right["name"].as_str())
            .then_with(|| {
                serde_json::to_string(left)
                    .unwrap_or_default()
                    .cmp(&serde_json::to_string(right).unwrap_or_default())
            })
    });
    Ok(json!({
        "type": type_name,
        "descriptor": descriptor,
        "elements": elements,
    }))
}

fn parse_element_value(
    reader: &mut Reader<'_>,
    pool: &[Option<CpEntry>],
    depth: usize,
    nodes: &mut usize,
) -> Result<Value, String> {
    if depth > MAX_ANNOTATION_DEPTH {
        return Err("Java annotation nesting too deep".to_string());
    }
    *nodes = nodes
        .checked_add(1)
        .ok_or_else(|| "Java annotation node count overflow".to_string())?;
    if *nodes > MAX_ANNOTATION_NODES {
        return Err("Java annotation limit exceeded".to_string());
    }
    let tag = reader.u8()?;
    match tag {
        b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z' => {
            let value_index = reader.u16()?;
            annotation_constant_value(pool, value_index, tag)
        }
        b's' => {
            let value_index = reader.u16()?;
            let text = cp_utf8(pool, value_index)?;
            Ok(json!({"tag": "s", "value": text}))
        }
        b'e' => {
            let type_index = reader.u16()?;
            let descriptor = cp_utf8(pool, type_index)?;
            validate_field_descriptor(&descriptor)?;
            let type_name = descriptor_class_name(&descriptor)
                .ok_or_else(|| "invalid Java annotation enum descriptor".to_string())?;
            let const_name = cp_utf8(pool, reader.u16()?)?;
            if const_name.is_empty() {
                return Err("empty Java annotation enum constant name".to_string());
            }
            Ok(json!({
                "tag": "e",
                "type": type_name,
                "descriptor": descriptor,
                "name": const_name,
            }))
        }
        b'c' => {
            let descriptor = cp_utf8(pool, reader.u16()?)?;
            if descriptor != "V" {
                validate_field_descriptor(&descriptor)?;
            }
            Ok(json!({"tag": "c", "descriptor": descriptor}))
        }
        b'@' => {
            let annotation = parse_annotation(reader, pool, depth + 1, nodes)?;
            Ok(json!({"tag": "@", "annotation": annotation}))
        }
        b'[' => {
            let count = reader.u16()? as usize;
            if count > MAX_ANNOTATION_NODES {
                return Err("Java annotation array limit exceeded".to_string());
            }
            let mut values = Vec::with_capacity(count.min(MAX_ANNOTATION_NODES));
            for _ in 0..count {
                values.push(parse_element_value(reader, pool, depth + 1, nodes)?);
            }
            Ok(json!({"tag": "[", "values": values}))
        }
        other => Err(format!("invalid Java annotation element tag 0x{other:02x}")),
    }
}

fn annotation_constant_value(
    pool: &[Option<CpEntry>],
    index: u16,
    tag: u8,
) -> Result<Value, String> {
    let entry = cp_entry(pool, index)?;
    let tag_text = char::from(tag).to_string();
    match tag {
        b'B' | b'C' | b'I' | b'S' | b'Z' => match entry {
            CpEntry::Integer(value) => {
                let value = *value;
                let valid = match tag {
                    b'B' => (-128..=127).contains(&value),
                    b'C' => (0..=0xffff).contains(&value),
                    b'S' => (-32768..=32767).contains(&value),
                    b'Z' => value == 0 || value == 1,
                    _ => true,
                };
                if !valid {
                    return Err(format!(
                        "invalid Java annotation constant #{index} for tag {tag_text}"
                    ));
                }
                Ok(json!({"tag": tag_text, "value": value}))
            }
            _ => Err(format!(
                "invalid Java annotation constant #{index} for tag {tag_text}"
            )),
        },
        b'J' => match entry {
            CpEntry::Long(value) => Ok(json!({"tag": "J", "value": value})),
            _ => Err(format!("invalid Java annotation long constant #{index}")),
        },
        b'F' => match entry {
            CpEntry::Float(bits) => Ok(json!({"tag": "F", "bits": format!("{bits:08x}")})),
            _ => Err(format!("invalid Java annotation float constant #{index}")),
        },
        b'D' => match entry {
            CpEntry::Double(bits) => Ok(json!({"tag": "D", "bits": format!("{bits:016x}")})),
            _ => Err(format!("invalid Java annotation double constant #{index}")),
        },
        _ => Err(format!("invalid Java annotation tag {tag_text}")),
    }
}

fn parse_type_annotations_attribute(
    payload: &[u8],
    pool: &[Option<CpEntry>],
    visibility: &str,
    attribute: &str,
) -> Result<Vec<Value>, String> {
    let mut reader = Reader::new(payload);
    let count = reader.u16()? as usize;
    if count > MAX_ANNOTATION_NODES {
        return Err(format!("Java {attribute} annotation limit exceeded"));
    }
    let mut nodes = 0usize;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let target_type = reader.u8()?;
        let (target_name, target) = parse_type_annotation_target(&mut reader, target_type)?;
        let path_length = reader.u8()? as usize;
        if path_length > MAX_TYPE_PATH_LENGTH {
            return Err("Java type annotation path too long".to_string());
        }
        let mut type_path = Vec::with_capacity(path_length);
        for _ in 0..path_length {
            let kind = reader.u8()?;
            let argument_index = reader.u8()?;
            let kind_name = match kind {
                0 => "array",
                1 => "inner_type",
                2 => "wildcard_bound",
                3 => "type_argument",
                _ => return Err("invalid Java type annotation path kind".to_string()),
            };
            if kind != 3 && argument_index != 0 {
                return Err("invalid Java type annotation path argument index".to_string());
            }
            type_path.push(json!({
                "kind": kind_name,
                "argument_index": argument_index,
            }));
        }
        let mut object = match parse_annotation(&mut reader, pool, 0, &mut nodes)? {
            Value::Object(object) => object,
            _ => return Err("internal Java annotation shape error".to_string()),
        };
        object.insert(
            "visibility".to_string(),
            Value::String(visibility.to_string()),
        );
        object.insert("target_type".to_string(), Value::from(target_type));
        object.insert(
            "target_type_name".to_string(),
            Value::String(target_name.to_string()),
        );
        object.insert("target".to_string(), target);
        object.insert("type_path".to_string(), Value::Array(type_path));
        entries.push(Value::Object(object));
    }
    ensure_exhausted(&reader, attribute)?;
    sort_json_values(&mut entries);
    Ok(entries)
}

fn parse_type_annotation_target(
    reader: &mut Reader<'_>,
    target_type: u8,
) -> Result<(&'static str, Value), String> {
    match target_type {
        0x00 => {
            let index = reader.u8()?;
            Ok(("type_parameter", json!({"type_parameter_index": index})))
        }
        0x01 => {
            let type_parameter_index = reader.u8()?;
            let bound_index = reader.u8()?;
            Ok((
                "type_parameter_bound",
                json!({
                    "type_parameter_index": type_parameter_index,
                    "bound_index": bound_index,
                }),
            ))
        }
        0x10 => {
            let index = reader.u16()?;
            Ok(("supertype", json!({"supertype_index": index})))
        }
        0x11 => {
            let index = reader.u8()?;
            Ok((
                "type_parameter_method",
                json!({"type_parameter_index": index}),
            ))
        }
        0x12 => {
            let type_parameter_index = reader.u8()?;
            let bound_index = reader.u8()?;
            Ok((
                "type_parameter_bound_method",
                json!({
                    "type_parameter_index": type_parameter_index,
                    "bound_index": bound_index,
                }),
            ))
        }
        0x13 => Ok(("field", json!({}))),
        0x14 => Ok(("method_return", json!({}))),
        0x15 => Ok(("method_receiver", json!({}))),
        0x16 => {
            let index = reader.u8()?;
            Ok(("formal_parameter", json!({"formal_parameter_index": index})))
        }
        0x17 => {
            let index = reader.u16()?;
            Ok(("throws", json!({"throws_type_index": index})))
        }
        0x40 | 0x41 => {
            let name = if target_type == 0x40 {
                "local_variable"
            } else {
                "resource_variable"
            };
            let count = reader.u16()? as usize;
            if count > MAX_LOCAL_VARIABLE_TARGETS {
                return Err("Java type annotation local variable table limit exceeded".to_string());
            }
            let mut table = Vec::with_capacity(count);
            for _ in 0..count {
                let start_pc = reader.u16()?;
                let length = reader.u16()?;
                let index = reader.u16()?;
                table.push(json!({
                    "start_pc": start_pc,
                    "length": length,
                    "index": index,
                }));
            }
            Ok((name, json!({"table": table})))
        }
        0x42 => {
            let index = reader.u16()?;
            Ok(("catch", json!({"exception_table_index": index})))
        }
        0x43..=0x46 => {
            let name = match target_type {
                0x43 => "instanceof",
                0x44 => "new",
                0x45 => "constructor_reference",
                _ => "method_reference",
            };
            let offset = reader.u16()?;
            Ok((name, json!({"offset": offset})))
        }
        0x47..=0x4b => {
            let name = match target_type {
                0x47 => "cast",
                0x48 => "constructor_invocation_type_argument",
                0x49 => "method_invocation_type_argument",
                0x4a => "constructor_reference_type_argument",
                _ => "method_reference_type_argument",
            };
            let offset = reader.u16()?;
            let type_argument_index = reader.u8()?;
            Ok((
                name,
                json!({
                    "offset": offset,
                    "type_argument_index": type_argument_index,
                }),
            ))
        }
        other => Err(format!(
            "invalid Java type annotation target type 0x{other:02x}"
        )),
    }
}

fn parse_parameter_annotations_attribute(
    payload: &[u8],
    pool: &[Option<CpEntry>],
    visibility: &str,
    attribute: &str,
) -> Result<Vec<(usize, Vec<Value>)>, String> {
    let mut reader = Reader::new(payload);
    let parameter_count = reader.u8()? as usize;
    let mut nodes = 0usize;
    let mut parameters = Vec::with_capacity(parameter_count);
    for parameter in 0..parameter_count {
        let annotation_count = reader.u16()? as usize;
        if annotation_count > MAX_ANNOTATION_NODES {
            return Err(format!("Java {attribute} annotation limit exceeded"));
        }
        let mut annotations = Vec::with_capacity(annotation_count.min(MAX_ANNOTATION_NODES));
        for _ in 0..annotation_count {
            let mut object = match parse_annotation(&mut reader, pool, 0, &mut nodes)? {
                Value::Object(object) => object,
                _ => return Err("internal Java annotation shape error".to_string()),
            };
            object.insert(
                "visibility".to_string(),
                Value::String(visibility.to_string()),
            );
            annotations.push(Value::Object(object));
        }
        sort_json_values(&mut annotations);
        parameters.push((parameter, annotations));
    }
    ensure_exhausted(&reader, attribute)?;
    Ok(parameters)
}

fn merge_parameter_annotations(
    target: &mut std::collections::BTreeMap<usize, Vec<Value>>,
    entries: Vec<(usize, Vec<Value>)>,
) {
    for (parameter, annotations) in entries {
        target.entry(parameter).or_default().extend(annotations);
    }
}

fn parse_method_parameters(
    payload: &[u8],
    pool: &[Option<CpEntry>],
    descriptor: &str,
) -> Result<Value, String> {
    let mut reader = Reader::new(payload);
    let count = reader.u8()? as usize;
    let mut parameters = Vec::with_capacity(count);
    for _ in 0..count {
        let name_index = reader.u16()?;
        let name = if name_index == 0 {
            Value::Null
        } else {
            let name = cp_utf8(pool, name_index)?;
            if name.is_empty() {
                return Err("empty Java MethodParameters name".to_string());
            }
            Value::String(name)
        };
        let access_flags = reader.u16()?;
        parameters.push(json!({
            "name": name,
            "access_flags": access_flags,
            "final": access_flags & 0x0010 != 0,
            "synthetic": access_flags & 0x1000 != 0,
            "mandated": access_flags & 0x8000 != 0,
        }));
    }
    ensure_exhausted(&reader, "MethodParameters")?;
    let expected = method_descriptor_parameter_count(descriptor);
    let mut object = Map::new();
    object.insert("count".to_string(), Value::from(count));
    object.insert(
        "matches_descriptor".to_string(),
        Value::Bool(count == expected),
    );
    object.insert("parameters".to_string(), Value::Array(parameters));
    let digest = canonical_digest(&Value::Object(object.clone()));
    object.insert("digest".to_string(), Value::String(digest));
    Ok(Value::Object(object))
}

fn method_descriptor_parameter_count(descriptor: &str) -> usize {
    let bytes = descriptor.as_bytes();
    let mut position = 1usize;
    let mut count = 0usize;
    while position < bytes.len() && bytes.get(position) != Some(&b')') {
        match parse_field_type(bytes, position) {
            Ok(next) => {
                position = next;
                count = count.saturating_add(1);
            }
            Err(_) => break,
        }
    }
    count
}

fn cp_module_name(pool: &[Option<CpEntry>], index: u16) -> Result<String, String> {
    match cp_entry(pool, index)? {
        CpEntry::Module { name_index } => {
            let name = cp_utf8(pool, *name_index)?;
            if name.is_empty() {
                return Err(format!("invalid Java Module constant #{index}"));
            }
            Ok(name)
        }
        _ => Err(format!("invalid Java Module constant #{index}")),
    }
}

fn cp_package_name(pool: &[Option<CpEntry>], index: u16) -> Result<String, String> {
    match cp_entry(pool, index)? {
        CpEntry::Package { name_index } => {
            let name = cp_utf8(pool, *name_index)?;
            if name.is_empty() {
                return Err(format!("invalid Java Package constant #{index}"));
            }
            Ok(name.replace('/', "."))
        }
        _ => Err(format!("invalid Java Package constant #{index}")),
    }
}

fn parse_module_attribute(payload: &[u8], pool: &[Option<CpEntry>]) -> Result<Value, String> {
    let mut reader = Reader::new(payload);
    let name = cp_module_name(pool, reader.u16()?)?;
    let flags = reader.u16()?;
    let version_index = reader.u16()?;
    let version = if version_index == 0 {
        Value::Null
    } else {
        Value::String(cp_utf8(pool, version_index)?)
    };
    let requires_count = reader.u16()? as usize;
    if requires_count > MAX_MODULE_ENTRIES {
        return Err("Java Module requires limit exceeded".to_string());
    }
    let mut requires = Vec::with_capacity(requires_count);
    for _ in 0..requires_count {
        let module = cp_module_name(pool, reader.u16()?)?;
        let requires_flags = reader.u16()?;
        let requires_version_index = reader.u16()?;
        let requires_version = if requires_version_index == 0 {
            Value::Null
        } else {
            Value::String(cp_utf8(pool, requires_version_index)?)
        };
        requires.push(json!({
            "module": module,
            "flags": requires_flags,
            "transitive": requires_flags & 0x0020 != 0,
            "static": requires_flags & 0x0040 != 0,
            "synthetic": requires_flags & 0x1000 != 0,
            "mandated": requires_flags & 0x8000 != 0,
            "version": requires_version,
        }));
    }
    let exports_count = reader.u16()? as usize;
    if exports_count > MAX_MODULE_ENTRIES {
        return Err("Java Module exports limit exceeded".to_string());
    }
    let mut exports = Vec::with_capacity(exports_count);
    for _ in 0..exports_count {
        let package = cp_package_name(pool, reader.u16()?)?;
        let exports_flags = reader.u16()?;
        let to_count = reader.u16()? as usize;
        if to_count > MAX_MODULE_ENTRIES {
            return Err("Java Module exports target limit exceeded".to_string());
        }
        let mut to = Vec::with_capacity(to_count);
        for _ in 0..to_count {
            to.push(Value::String(class_name(pool, reader.u16()?)?));
        }
        sort_json_values(&mut to);
        exports.push(json!({
            "package": package,
            "flags": exports_flags,
            "synthetic": exports_flags & 0x1000 != 0,
            "mandated": exports_flags & 0x8000 != 0,
            "to": to,
        }));
    }
    let opens_count = reader.u16()? as usize;
    if opens_count > MAX_MODULE_ENTRIES {
        return Err("Java Module opens limit exceeded".to_string());
    }
    let mut opens = Vec::with_capacity(opens_count);
    for _ in 0..opens_count {
        let package = cp_package_name(pool, reader.u16()?)?;
        let opens_flags = reader.u16()?;
        let to_count = reader.u16()? as usize;
        if to_count > MAX_MODULE_ENTRIES {
            return Err("Java Module opens target limit exceeded".to_string());
        }
        let mut to = Vec::with_capacity(to_count);
        for _ in 0..to_count {
            to.push(Value::String(class_name(pool, reader.u16()?)?));
        }
        sort_json_values(&mut to);
        opens.push(json!({
            "package": package,
            "flags": opens_flags,
            "synthetic": opens_flags & 0x1000 != 0,
            "mandated": opens_flags & 0x8000 != 0,
            "to": to,
        }));
    }
    let uses_count = reader.u16()? as usize;
    if uses_count > MAX_MODULE_ENTRIES {
        return Err("Java Module uses limit exceeded".to_string());
    }
    let mut uses = Vec::with_capacity(uses_count);
    for _ in 0..uses_count {
        uses.push(Value::String(class_name(pool, reader.u16()?)?));
    }
    sort_json_values(&mut uses);
    let provides_count = reader.u16()? as usize;
    if provides_count > MAX_MODULE_ENTRIES {
        return Err("Java Module provides limit exceeded".to_string());
    }
    let mut provides = Vec::with_capacity(provides_count);
    for _ in 0..provides_count {
        let service = class_name(pool, reader.u16()?)?;
        let with_count = reader.u16()? as usize;
        if with_count > MAX_MODULE_ENTRIES {
            return Err("Java Module provides implementation limit exceeded".to_string());
        }
        let mut providers = Vec::with_capacity(with_count);
        for _ in 0..with_count {
            providers.push(Value::String(class_name(pool, reader.u16()?)?));
        }
        sort_json_values(&mut providers);
        provides.push(json!({
            "service": service,
            "with": providers,
        }));
    }
    ensure_exhausted(&reader, "Module")?;
    sort_json_values(&mut requires);
    sort_json_values(&mut exports);
    sort_json_values(&mut opens);
    sort_json_values(&mut provides);
    let mut object = Map::new();
    object.insert("name".to_string(), Value::String(name));
    object.insert("flags".to_string(), Value::from(flags));
    object.insert("open".to_string(), Value::Bool(flags & 0x0020 != 0));
    object.insert("synthetic".to_string(), Value::Bool(flags & 0x1000 != 0));
    object.insert("mandated".to_string(), Value::Bool(flags & 0x8000 != 0));
    object.insert("version".to_string(), version);
    object.insert("requires".to_string(), Value::Array(requires));
    object.insert("exports".to_string(), Value::Array(exports));
    object.insert("opens".to_string(), Value::Array(opens));
    object.insert("uses".to_string(), Value::Array(uses));
    object.insert("provides".to_string(), Value::Array(provides));
    let digest = canonical_digest(&Value::Object(object.clone()));
    object.insert("digest".to_string(), Value::String(digest));
    Ok(Value::Object(object))
}

fn parse_module_packages(payload: &[u8], pool: &[Option<CpEntry>]) -> Result<Vec<String>, String> {
    let mut reader = Reader::new(payload);
    let count = reader.u16()? as usize;
    if count > MAX_MODULE_ENTRIES {
        return Err("Java ModulePackages limit exceeded".to_string());
    }
    let mut packages = Vec::with_capacity(count);
    for _ in 0..count {
        packages.push(cp_package_name(pool, reader.u16()?)?);
    }
    ensure_exhausted(&reader, "ModulePackages")?;
    packages.sort();
    packages.dedup();
    Ok(packages)
}

fn parse_code_attribute(
    payload: &[u8],
    constant_pool: &[Option<CpEntry>],
) -> Result<CodeData, String> {
    let mut reader = Reader::new(payload);
    let max_stack = reader.u16()?;
    let max_locals = reader.u16()?;
    let code_length = reader.u32()? as usize;
    if code_length == 0 || code_length > 65535 {
        return Err("invalid Java code length".to_string());
    }
    let bytecode = reader.bytes(code_length)?.to_vec();
    let exception_count = reader.u16()? as usize;
    let mut exception_table = Vec::with_capacity(exception_count);
    for _ in 0..exception_count {
        let start_pc = reader.u16()?;
        let end_pc = reader.u16()?;
        let handler_pc = reader.u16()?;
        let catch_type = reader.u16()?;
        if start_pc >= end_pc
            || usize::from(end_pc) > code_length
            || usize::from(handler_pc) >= code_length
        {
            return Err("invalid Java exception table range".to_string());
        }
        if catch_type != 0 {
            class_name(constant_pool, catch_type)?;
        }
        exception_table.push(RawExceptionEntry {
            start_pc,
            end_pc,
            handler_pc,
            catch_type,
        });
    }
    let nested_attribute_count = reader.u16()?;
    let mut type_annotations = Vec::new();
    for _ in 0..nested_attribute_count {
        let (attribute_name, payload) = read_attribute(&mut reader, constant_pool)?;
        match attribute_name.as_str() {
            "RuntimeVisibleTypeAnnotations" => {
                type_annotations.extend(parse_type_annotations_attribute(
                    payload,
                    constant_pool,
                    "runtime_visible",
                    "RuntimeVisibleTypeAnnotations",
                )?);
            }
            "RuntimeInvisibleTypeAnnotations" => {
                type_annotations.extend(parse_type_annotations_attribute(
                    payload,
                    constant_pool,
                    "runtime_invisible",
                    "RuntimeInvisibleTypeAnnotations",
                )?);
            }
            _ => {}
        }
    }
    ensure_exhausted(&reader, "Code")?;
    sort_json_values(&mut type_annotations);
    Ok(CodeData {
        max_stack,
        max_locals,
        bytecode,
        exception_table,
        type_annotations,
    })
}

fn parse_inner_classes(
    payload: &[u8],
    constant_pool: &[Option<CpEntry>],
) -> Result<Vec<Value>, String> {
    let mut reader = Reader::new(payload);
    let count = reader.u16()?;
    let mut classes = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let inner_class = class_name(constant_pool, reader.u16()?)?;
        let outer_index = reader.u16()?;
        let outer_class = if outer_index == 0 {
            Value::Null
        } else {
            Value::String(class_name(constant_pool, outer_index)?)
        };
        let inner_name_index = reader.u16()?;
        let inner_name = if inner_name_index == 0 {
            Value::Null
        } else {
            Value::String(cp_utf8(constant_pool, inner_name_index)?)
        };
        let access_flags = reader.u16()?;
        classes.push(json!({
            "inner_class": inner_class,
            "outer_class": outer_class,
            "inner_name": inner_name,
            "access_flags": access_flags,
        }));
    }
    ensure_exhausted(&reader, "InnerClasses")?;
    sort_json_values(&mut classes);
    Ok(classes)
}

fn parse_enclosing_method(
    payload: &[u8],
    constant_pool: &[Option<CpEntry>],
) -> Result<Value, String> {
    let mut reader = Reader::new(payload);
    let class = class_name(constant_pool, reader.u16()?)?;
    let method_index = reader.u16()?;
    let (name, descriptor) = if method_index == 0 {
        (Value::Null, Value::Null)
    } else {
        let (name, descriptor) = name_and_type(constant_pool, method_index)?;
        if name.is_empty() {
            return Err("empty Java enclosing method name".to_string());
        }
        validate_method_descriptor(&descriptor)?;
        (Value::String(name), Value::String(descriptor))
    };
    ensure_exhausted(&reader, "EnclosingMethod")?;
    Ok(json!({
        "class": class,
        "name": name,
        "descriptor": descriptor,
    }))
}

fn parse_class_list(
    payload: &[u8],
    constant_pool: &[Option<CpEntry>],
    attribute: &str,
) -> Result<Vec<String>, String> {
    let mut reader = Reader::new(payload);
    let count = reader.u16()?;
    let mut classes = Vec::with_capacity(count as usize);
    for _ in 0..count {
        classes.push(class_name(constant_pool, reader.u16()?)?);
    }
    ensure_exhausted(&reader, attribute)?;
    classes.sort();
    Ok(classes)
}

fn parse_record_attribute(
    payload: &[u8],
    constant_pool: &[Option<CpEntry>],
) -> Result<Vec<Value>, String> {
    let mut reader = Reader::new(payload);
    let count = reader.u16()?;
    let mut components = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let name = cp_utf8(constant_pool, reader.u16()?)?;
        let descriptor = cp_utf8(constant_pool, reader.u16()?)?;
        if name.is_empty() {
            return Err("empty Java record component name".to_string());
        }
        validate_field_descriptor(&descriptor)?;
        let attribute_count = reader.u16()?;
        let mut signature = None;
        for _ in 0..attribute_count {
            let (attribute_name, attribute_payload) = read_attribute(&mut reader, constant_pool)?;
            if attribute_name == "Signature" {
                let mut attr = Reader::new(attribute_payload);
                let signature_index = attr.u16()?;
                ensure_exhausted(&attr, "Signature")?;
                signature = Some(cp_utf8(constant_pool, signature_index)?);
            }
        }
        let mut component = Map::new();
        component.insert("name".to_string(), Value::String(name));
        component.insert("descriptor".to_string(), Value::String(descriptor));
        if let Some(signature) = signature {
            component.insert("signature".to_string(), Value::String(signature));
        }
        components.push(Value::Object(component));
    }
    ensure_exhausted(&reader, "Record")?;
    Ok(components)
}

fn parse_bootstrap_methods(
    payload: &[u8],
    constant_pool: &[Option<CpEntry>],
) -> Result<Vec<RawBootstrapMethod>, String> {
    let mut reader = Reader::new(payload);
    let count = reader.u16()?;
    let mut methods = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let method_ref = reader.u16()?;
        if !matches!(
            cp_entry(constant_pool, method_ref)?,
            CpEntry::MethodHandle { .. }
        ) {
            return Err("invalid Java bootstrap method handle".to_string());
        }
        let argument_count = reader.u16()?;
        let mut arguments = Vec::with_capacity(argument_count as usize);
        for _ in 0..argument_count {
            let argument = reader.u16()?;
            let entry = cp_entry(constant_pool, argument)?;
            if !matches!(
                entry,
                CpEntry::Integer(_)
                    | CpEntry::Float(_)
                    | CpEntry::Long(_)
                    | CpEntry::Double(_)
                    | CpEntry::String(_)
                    | CpEntry::Class(_)
                    | CpEntry::MethodHandle { .. }
                    | CpEntry::MethodType { .. }
                    | CpEntry::Dynamic { .. }
            ) {
                return Err(format!(
                    "invalid Java bootstrap argument constant #{argument}"
                ));
            }
            arguments.push(argument);
        }
        methods.push(RawBootstrapMethod {
            method_ref,
            arguments,
        });
    }
    ensure_exhausted(&reader, "BootstrapMethods")?;
    Ok(methods)
}

fn constant_value_json(
    pool: &[Option<CpEntry>],
    index: u16,
    descriptor: &str,
) -> Result<Value, String> {
    let entry = cp_entry(pool, index)?;
    match (descriptor, entry) {
        ("J", CpEntry::Long(value)) => Ok(json!({"type": "long", "value": value})),
        ("D", CpEntry::Double(bits)) => {
            Ok(json!({"type": "double", "bits": format!("{bits:016x}")}))
        }
        ("F", CpEntry::Float(bits)) => Ok(json!({"type": "float", "bits": format!("{bits:08x}")})),
        ("I" | "B" | "C" | "S" | "Z", CpEntry::Integer(value)) => {
            Ok(json!({"type": "integer", "value": value}))
        }
        ("Ljava/lang/String;", CpEntry::String(text_index)) => Ok(json!({
            "type": "string",
            "value": cp_utf8(pool, *text_index)?,
        })),
        _ => Err(format!(
            "invalid Java ConstantValue constant #{index} for descriptor {descriptor}"
        )),
    }
}

fn read_attribute<'a>(
    reader: &mut Reader<'a>,
    constant_pool: &[Option<CpEntry>],
) -> Result<(String, &'a [u8]), String> {
    let name = cp_utf8(constant_pool, reader.u16()?)?;
    let length = reader.u32()? as usize;
    let payload = reader.bytes(length)?;
    Ok((name, payload))
}

fn cp_entry(pool: &[Option<CpEntry>], index: u16) -> Result<&CpEntry, String> {
    pool.get(index as usize)
        .and_then(Option::as_ref)
        .ok_or_else(|| format!("invalid Java constant pool index #{index}"))
}

fn cp_utf8(pool: &[Option<CpEntry>], index: u16) -> Result<String, String> {
    match cp_entry(pool, index)? {
        CpEntry::Utf8(text) => Ok(text.clone()),
        _ => Err(format!("invalid Java UTF-8 constant #{index}")),
    }
}

fn name_and_type(pool: &[Option<CpEntry>], index: u16) -> Result<(String, String), String> {
    match cp_entry(pool, index)? {
        CpEntry::NameAndType {
            name_index,
            descriptor_index,
        } => Ok((
            cp_utf8(pool, *name_index)?,
            cp_utf8(pool, *descriptor_index)?,
        )),
        _ => Err(format!("invalid Java NameAndType constant #{index}")),
    }
}

fn class_internal_name(pool: &[Option<CpEntry>], class_index: u16) -> Result<String, String> {
    match cp_entry(pool, class_index)? {
        CpEntry::Class(name_index) => {
            let name = cp_utf8(pool, *name_index)?;
            if name.is_empty() {
                return Err(format!("empty Java class name in constant #{class_index}"));
            }
            Ok(name)
        }
        _ => Err(format!("invalid Java Class constant #{class_index}")),
    }
}

fn class_name(pool: &[Option<CpEntry>], class_index: u16) -> Result<String, String> {
    Ok(class_internal_name(pool, class_index)?.replace('/', "."))
}

fn ensure_exhausted(reader: &Reader<'_>, attribute: &str) -> Result<(), String> {
    if reader.position != reader.data.len() {
        return Err(format!("trailing bytes in Java {attribute} attribute"));
    }
    Ok(())
}

fn sort_json_values(values: &mut [Value]) {
    values.sort_by(|left, right| {
        serde_json::to_string(left)
            .unwrap_or_default()
            .cmp(&serde_json::to_string(right).unwrap_or_default())
    });
}

fn validate_field_descriptor(descriptor: &str) -> Result<(), String> {
    let bytes = descriptor.as_bytes();
    let end = parse_field_type(bytes, 0)?;
    if end != bytes.len() {
        return Err(format!("invalid Java field descriptor {descriptor}"));
    }
    Ok(())
}

fn parse_field_type(bytes: &[u8], mut position: usize) -> Result<usize, String> {
    let mut dimensions = 0usize;
    while bytes.get(position) == Some(&b'[') {
        dimensions += 1;
        if dimensions > 255 {
            return Err("Java descriptor has too many array dimensions".to_string());
        }
        position += 1;
    }
    match bytes.get(position).copied() {
        Some(b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z') => Ok(position + 1),
        Some(b'L') => {
            let start = position + 1;
            let relative = bytes[start..]
                .iter()
                .position(|byte| *byte == b';')
                .ok_or_else(|| "invalid Java object descriptor".to_string())?;
            let name = &bytes[start..start + relative];
            if name.is_empty() || name.iter().any(|byte| matches!(byte, b'.' | b'[' | b';')) {
                return Err("invalid Java object descriptor".to_string());
            }
            Ok(start + relative + 1)
        }
        _ => Err("invalid Java field descriptor".to_string()),
    }
}

fn validate_method_descriptor(descriptor: &str) -> Result<(), String> {
    let bytes = descriptor.as_bytes();
    if bytes.first() != Some(&b'(') {
        return Err(format!("invalid Java method descriptor {descriptor}"));
    }
    let mut position = 1;
    while bytes.get(position) != Some(&b')') {
        if position >= bytes.len() {
            return Err(format!("invalid Java method descriptor {descriptor}"));
        }
        position = parse_field_type(bytes, position)?;
    }
    position += 1;
    if bytes.get(position) == Some(&b'V') {
        position += 1;
    } else {
        position = parse_field_type(bytes, position)?;
    }
    if position != bytes.len() {
        return Err(format!("invalid Java method descriptor {descriptor}"));
    }
    Ok(())
}

fn decode_modified_utf8(bytes: &[u8]) -> Result<String, String> {
    let mut units: Vec<u16> = Vec::with_capacity(bytes.len());
    let mut position = 0;
    while position < bytes.len() {
        let first = bytes[position];
        if first & 0x80 == 0 {
            units.push(u16::from(first));
            position += 1;
        } else if first & 0xe0 == 0xc0 {
            let second = *bytes
                .get(position + 1)
                .ok_or_else(|| "truncated Java modified UTF-8".to_string())?;
            if second & 0xc0 != 0x80 {
                return Err("invalid Java modified UTF-8 continuation".to_string());
            }
            let code_unit = (u16::from(first & 0x1f) << 6) | u16::from(second & 0x3f);
            if code_unit < 0x80 && !(first == 0xc0 && second == 0x80) {
                return Err("overlong Java modified UTF-8 sequence".to_string());
            }
            units.push(code_unit);
            position += 2;
        } else if first & 0xf0 == 0xe0 {
            let second = *bytes
                .get(position + 1)
                .ok_or_else(|| "truncated Java modified UTF-8".to_string())?;
            let third = *bytes
                .get(position + 2)
                .ok_or_else(|| "truncated Java modified UTF-8".to_string())?;
            if second & 0xc0 != 0x80 || third & 0xc0 != 0x80 {
                return Err("invalid Java modified UTF-8 continuation".to_string());
            }
            let code_unit = (u16::from(first & 0x0f) << 12)
                | (u16::from(second & 0x3f) << 6)
                | u16::from(third & 0x3f);
            if code_unit < 0x800 {
                return Err("overlong Java modified UTF-8 sequence".to_string());
            }
            units.push(code_unit);
            position += 3;
        } else if first & 0xf8 == 0xf0 {
            let second = *bytes
                .get(position + 1)
                .ok_or_else(|| "truncated Java modified UTF-8".to_string())?;
            let third = *bytes
                .get(position + 2)
                .ok_or_else(|| "truncated Java modified UTF-8".to_string())?;
            let fourth = *bytes
                .get(position + 3)
                .ok_or_else(|| "truncated Java modified UTF-8".to_string())?;
            if second & 0xc0 != 0x80 || third & 0xc0 != 0x80 || fourth & 0xc0 != 0x80 {
                return Err("invalid Java modified UTF-8 continuation".to_string());
            }
            let scalar = (u32::from(first & 0x07) << 18)
                | (u32::from(second & 0x3f) << 12)
                | (u32::from(third & 0x3f) << 6)
                | u32::from(fourth & 0x3f);
            if !(0x10000..=0x10ffff).contains(&scalar) {
                return Err("invalid Java modified UTF-8 code point".to_string());
            }
            let character =
                char::from_u32(scalar).ok_or_else(|| "invalid Java code point".to_string())?;
            let mut buffer = [0u16; 2];
            units.extend_from_slice(character.encode_utf16(&mut buffer));
            position += 4;
        } else {
            return Err("invalid Java modified UTF-8 lead byte".to_string());
        }
    }
    let mut result = String::new();
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        if (0xd800..=0xdbff).contains(&unit) && index + 1 < units.len() {
            let low = units[index + 1];
            if (0xdc00..=0xdfff).contains(&low) {
                let scalar =
                    0x10000 + ((u32::from(unit) - 0xd800) << 10) + (u32::from(low) - 0xdc00);
                if let Some(character) = char::from_u32(scalar) {
                    result.push(character);
                    index += 2;
                    continue;
                }
            }
        }
        if (0xd800..=0xdfff).contains(&unit) {
            result.push('\u{fffd}');
        } else {
            result.push(char::from_u32(u32::from(unit)).unwrap_or('\u{fffd}'));
        }
        index += 1;
    }
    Ok(result)
}

fn normalized_code_digest(
    code: &[u8],
    pool: &[Option<CpEntry>],
    resolver: &ConstantResolver<'_>,
) -> Result<u64, String> {
    let mut writer = DigestWriter::default();
    let mut position = 0usize;
    while position < code.len() {
        let instruction_start = position;
        let opcode = read_code_u8(code, &mut position)?;
        match opcode {
            0x00..=0x0f => writer.raw(&[opcode]),
            0x10 => {
                let value = read_code_u8(code, &mut position)?;
                writer.raw(&[opcode, value]);
            }
            0x11 => {
                let value = read_code_u16(code, &mut position)?;
                writer.raw(&[opcode]);
                writer.u16(value);
            }
            0x12 | 0x13 => {
                let index = if opcode == 0x12 {
                    u16::from(read_code_u8(code, &mut position)?)
                } else {
                    read_code_u16(code, &mut position)?
                };
                let token = resolver.ldc_token(pool, index)?;
                // `ldc` and `ldc_w` are layout-equivalent spellings of the same load.
                writer.raw(&[0x12]);
                writer.token(&token);
            }
            0x14 => {
                let index = read_code_u16(code, &mut position)?;
                let token = resolver.ldc2_token(pool, index)?;
                writer.raw(&[0x14]);
                writer.token(&token);
            }
            0x15..=0x19 | 0x36..=0x3a => {
                let index = read_code_u8(code, &mut position)?;
                writer.raw(&[opcode]);
                writer.u16(u16::from(index));
            }
            0x1a..=0x83 => writer.raw(&[opcode]),
            0x84 => {
                let index = read_code_u8(code, &mut position)?;
                let constant = read_code_u8(code, &mut position)?;
                writer.raw(&[opcode]);
                writer.u16(u16::from(index));
                writer.raw(&[constant]);
            }
            0x85..=0x98 => writer.raw(&[opcode]),
            0x99..=0xa8 => {
                let offset = read_code_i16(code, &mut position)?;
                validate_branch(instruction_start, i32::from(offset), code.len())?;
                writer.raw(&[opcode]);
                writer.u16(offset as u16);
            }
            0xa9 => {
                let index = read_code_u8(code, &mut position)?;
                writer.raw(&[opcode]);
                writer.u16(u16::from(index));
            }
            0xaa => {
                skip_switch_padding(code, &mut position)?;
                let default_offset = read_code_i32(code, &mut position)?;
                let low = read_code_i32(code, &mut position)?;
                let high = read_code_i32(code, &mut position)?;
                if low > high {
                    return Err("invalid Java tableswitch bounds".to_string());
                }
                let count = i64::from(high) - i64::from(low) + 1;
                if count > (code.len().saturating_sub(position) / 4) as i64 {
                    return Err("truncated Java bytecode".to_string());
                }
                validate_branch(instruction_start, default_offset, code.len())?;
                writer.raw(&[opcode]);
                writer.u32(default_offset as u32);
                writer.u32(low as u32);
                writer.u32(high as u32);
                for _ in 0..count {
                    let offset = read_code_i32(code, &mut position)?;
                    validate_branch(instruction_start, offset, code.len())?;
                    writer.u32(offset as u32);
                }
            }
            0xab => {
                skip_switch_padding(code, &mut position)?;
                let default_offset = read_code_i32(code, &mut position)?;
                let pairs = read_code_i32(code, &mut position)?;
                if pairs < 0 || i64::from(pairs) > (code.len().saturating_sub(position) / 8) as i64
                {
                    return Err("invalid Java lookupswitch pairs".to_string());
                }
                validate_branch(instruction_start, default_offset, code.len())?;
                writer.raw(&[opcode]);
                writer.u32(default_offset as u32);
                writer.u32(pairs as u32);
                let mut previous_match = None;
                for _ in 0..pairs {
                    let matched = read_code_i32(code, &mut position)?;
                    let offset = read_code_i32(code, &mut position)?;
                    if let Some(previous) = previous_match
                        && matched <= previous
                    {
                        return Err("unsorted Java lookupswitch keys".to_string());
                    }
                    previous_match = Some(matched);
                    validate_branch(instruction_start, offset, code.len())?;
                    writer.u32(matched as u32);
                    writer.u32(offset as u32);
                }
            }
            0xac..=0xb1 => writer.raw(&[opcode]),
            0xb2..=0xb5 => {
                let index = read_code_u16(code, &mut position)?;
                if !matches!(cp_entry(pool, index)?, CpEntry::Fieldref { .. }) {
                    return Err(format!("invalid Java field instruction constant #{index}"));
                }
                let token = resolver.token(index)?;
                writer.raw(&[opcode]);
                writer.token(&token);
            }
            0xb6..=0xb8 => {
                let index = read_code_u16(code, &mut position)?;
                if !matches!(
                    cp_entry(pool, index)?,
                    CpEntry::Methodref { .. } | CpEntry::InterfaceMethodref { .. }
                ) {
                    return Err(format!("invalid Java method instruction constant #{index}"));
                }
                let token = resolver.token(index)?;
                writer.raw(&[opcode]);
                writer.token(&token);
            }
            0xb9 => {
                let index = read_code_u16(code, &mut position)?;
                if !matches!(cp_entry(pool, index)?, CpEntry::InterfaceMethodref { .. }) {
                    return Err(format!("invalid Java invokeinterface constant #{index}"));
                }
                let count = read_code_u8(code, &mut position)?;
                let reserved = read_code_u8(code, &mut position)?;
                if count == 0 || reserved != 0 {
                    return Err("invalid Java invokeinterface operands".to_string());
                }
                let token = resolver.token(index)?;
                writer.raw(&[opcode]);
                writer.token(&token);
                writer.raw(&[count]);
            }
            0xba => {
                let index = read_code_u16(code, &mut position)?;
                if !matches!(cp_entry(pool, index)?, CpEntry::InvokeDynamic { .. }) {
                    return Err(format!("invalid Java invokedynamic constant #{index}"));
                }
                let reserved_first = read_code_u8(code, &mut position)?;
                let reserved_second = read_code_u8(code, &mut position)?;
                if reserved_first != 0 || reserved_second != 0 {
                    return Err("invalid Java invokedynamic operands".to_string());
                }
                let token = resolver.token(index)?;
                writer.raw(&[opcode]);
                writer.token(&token);
            }
            0xbb | 0xbd | 0xc0 | 0xc1 => {
                let index = read_code_u16(code, &mut position)?;
                if !matches!(cp_entry(pool, index)?, CpEntry::Class { .. }) {
                    return Err(format!("invalid Java class instruction constant #{index}"));
                }
                let token = resolver.token(index)?;
                writer.raw(&[opcode]);
                writer.token(&token);
            }
            0xbc => {
                let atype = read_code_u8(code, &mut position)?;
                if !(4..=11).contains(&atype) {
                    return Err("invalid Java newarray type".to_string());
                }
                writer.raw(&[opcode, atype]);
            }
            0xbe | 0xbf | 0xc2 | 0xc3 => writer.raw(&[opcode]),
            0xc4 => {
                let sub_opcode = read_code_u8(code, &mut position)?;
                match sub_opcode {
                    0x15..=0x19 | 0x36..=0x3a | 0xa9 => {
                        let index = read_code_u16(code, &mut position)?;
                        writer.raw(&[sub_opcode]);
                        writer.u16(index);
                    }
                    0x84 => {
                        let index = read_code_u16(code, &mut position)?;
                        let constant = read_code_u8(code, &mut position)?;
                        writer.raw(&[sub_opcode]);
                        writer.u16(index);
                        writer.raw(&[constant]);
                    }
                    _ => return Err("invalid Java wide instruction".to_string()),
                }
            }
            0xc5 => {
                let index = read_code_u16(code, &mut position)?;
                if !matches!(cp_entry(pool, index)?, CpEntry::Class { .. }) {
                    return Err(format!("invalid Java multianewarray constant #{index}"));
                }
                let dimensions = read_code_u8(code, &mut position)?;
                if dimensions == 0 {
                    return Err("invalid Java multianewarray dimensions".to_string());
                }
                let token = resolver.token(index)?;
                writer.raw(&[opcode]);
                writer.token(&token);
                writer.raw(&[dimensions]);
            }
            0xc6 | 0xc7 => {
                let offset = read_code_i16(code, &mut position)?;
                validate_branch(instruction_start, i32::from(offset), code.len())?;
                writer.raw(&[opcode]);
                writer.u16(offset as u16);
            }
            0xc8 | 0xc9 => {
                let offset = read_code_i32(code, &mut position)?;
                validate_branch(instruction_start, offset, code.len())?;
                writer.raw(&[opcode]);
                writer.u32(offset as u32);
            }
            other => {
                return Err(format!("invalid Java bytecode opcode 0x{other:02x}"));
            }
        }
    }
    Ok(fnv1a64(&writer.bytes))
}

fn read_code_u8(code: &[u8], position: &mut usize) -> Result<u8, String> {
    let byte = *code
        .get(*position)
        .ok_or_else(|| "truncated Java bytecode".to_string())?;
    *position += 1;
    Ok(byte)
}

fn read_code_u16(code: &[u8], position: &mut usize) -> Result<u16, String> {
    let first = read_code_u8(code, position)?;
    let second = read_code_u8(code, position)?;
    Ok(u16::from_be_bytes([first, second]))
}

fn read_code_i16(code: &[u8], position: &mut usize) -> Result<i16, String> {
    Ok(read_code_u16(code, position)? as i16)
}

fn read_code_u32(code: &[u8], position: &mut usize) -> Result<u32, String> {
    let bytes = [
        read_code_u8(code, position)?,
        read_code_u8(code, position)?,
        read_code_u8(code, position)?,
        read_code_u8(code, position)?,
    ];
    Ok(u32::from_be_bytes(bytes))
}

fn read_code_i32(code: &[u8], position: &mut usize) -> Result<i32, String> {
    Ok(read_code_u32(code, position)? as i32)
}

fn skip_switch_padding(code: &[u8], position: &mut usize) -> Result<(), String> {
    let padding = (4 - (*position % 4)) % 4;
    for _ in 0..padding {
        if read_code_u8(code, position)? != 0 {
            return Err("non-zero Java switch padding".to_string());
        }
    }
    Ok(())
}

fn validate_branch(pc: usize, offset: i32, code_length: usize) -> Result<(), String> {
    let target = pc as i64 + i64::from(offset);
    if target < 0 || target >= code_length as i64 {
        return Err("Java branch target out of range".to_string());
    }
    Ok(())
}

#[derive(Default)]
struct DigestWriter {
    bytes: Vec<u8>,
}

impl DigestWriter {
    fn raw(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn u16(&mut self, value: u16) {
        self.bytes.extend_from_slice(&value.to_be_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_be_bytes());
    }

    fn token(&mut self, token: &str) {
        self.u32(token.len() as u32);
        self.raw(token.as_bytes());
    }
}

struct ConstantResolver<'a> {
    pool: &'a [Option<CpEntry>],
    bootstrap_methods: &'a [RawBootstrapMethod],
}

impl<'a> ConstantResolver<'a> {
    fn new(pool: &'a [Option<CpEntry>], bootstrap_methods: &'a [RawBootstrapMethod]) -> Self {
        Self {
            pool,
            bootstrap_methods,
        }
    }

    fn token(&self, index: u16) -> Result<String, String> {
        let value = self.resolve(index)?;
        serde_json::to_string(&value).map_err(|error| error.to_string())
    }

    fn ldc_token(&self, pool: &[Option<CpEntry>], index: u16) -> Result<String, String> {
        match cp_entry(pool, index)? {
            CpEntry::Integer(_)
            | CpEntry::Float(_)
            | CpEntry::String(_)
            | CpEntry::Class(_)
            | CpEntry::MethodType { .. }
            | CpEntry::MethodHandle { .. } => self.token(index),
            CpEntry::Dynamic {
                name_and_type_index,
                ..
            } => {
                let (_, descriptor) = name_and_type(pool, *name_and_type_index)?;
                if descriptor == "J" || descriptor == "D" {
                    return Err(format!(
                        "Java ldc references wide dynamic constant #{index}"
                    ));
                }
                self.token(index)
            }
            _ => Err(format!("invalid Java ldc constant #{index}")),
        }
    }

    fn ldc2_token(&self, pool: &[Option<CpEntry>], index: u16) -> Result<String, String> {
        match cp_entry(pool, index)? {
            CpEntry::Long(_) | CpEntry::Double(_) => self.token(index),
            CpEntry::Dynamic {
                name_and_type_index,
                ..
            } => {
                let (_, descriptor) = name_and_type(pool, *name_and_type_index)?;
                if descriptor != "J" && descriptor != "D" {
                    return Err(format!(
                        "Java ldc2_w references narrow dynamic constant #{index}"
                    ));
                }
                self.token(index)
            }
            _ => Err(format!("invalid Java ldc2_w constant #{index}")),
        }
    }

    fn resolve(&self, index: u16) -> Result<Value, String> {
        self.resolve_inner(index, &mut Vec::new(), 0)
    }

    fn resolve_inner(
        &self,
        index: u16,
        visiting: &mut Vec<u16>,
        depth: usize,
    ) -> Result<Value, String> {
        if depth > MAX_BOOTSTRAP_DEPTH {
            return Err("Java bootstrap method nesting too deep".to_string());
        }
        match cp_entry(self.pool, index)? {
            CpEntry::Utf8(text) => Ok(json!({"type": "utf8", "value": text})),
            CpEntry::Integer(value) => Ok(json!({"type": "integer", "value": value})),
            CpEntry::Float(bits) => Ok(json!({"type": "float", "bits": format!("{bits:08x}")})),
            CpEntry::Long(value) => Ok(json!({"type": "long", "value": value})),
            CpEntry::Double(bits) => Ok(json!({"type": "double", "bits": format!("{bits:016x}")})),
            CpEntry::Class(name_index) => Ok(json!({
                "type": "class",
                "name": cp_utf8(self.pool, *name_index)?.replace('/', "."),
            })),
            CpEntry::String(text_index) => Ok(json!({
                "type": "string",
                "value": cp_utf8(self.pool, *text_index)?,
            })),
            CpEntry::Fieldref {
                class_index,
                name_and_type_index,
            } => {
                let (name, descriptor) = name_and_type(self.pool, *name_and_type_index)?;
                Ok(json!({
                    "type": "field",
                    "class": class_name(self.pool, *class_index)?,
                    "name": name,
                    "descriptor": descriptor,
                }))
            }
            CpEntry::Methodref {
                class_index,
                name_and_type_index,
            } => {
                let (name, descriptor) = name_and_type(self.pool, *name_and_type_index)?;
                Ok(json!({
                    "type": "method",
                    "class": class_name(self.pool, *class_index)?,
                    "name": name,
                    "descriptor": descriptor,
                }))
            }
            CpEntry::InterfaceMethodref {
                class_index,
                name_and_type_index,
            } => {
                let (name, descriptor) = name_and_type(self.pool, *name_and_type_index)?;
                Ok(json!({
                    "type": "interface_method",
                    "class": class_name(self.pool, *class_index)?,
                    "name": name,
                    "descriptor": descriptor,
                }))
            }
            CpEntry::NameAndType {
                name_index,
                descriptor_index,
            } => Ok(json!({
                "type": "name_and_type",
                "name": cp_utf8(self.pool, *name_index)?,
                "descriptor": cp_utf8(self.pool, *descriptor_index)?,
            })),
            CpEntry::MethodHandle {
                reference_kind,
                reference_index,
            } => Ok(json!({
                "type": "method_handle",
                "kind": reference_kind,
                "target": self.resolve_inner(*reference_index, visiting, depth + 1)?,
            })),
            CpEntry::MethodType { descriptor_index } => Ok(json!({
                "type": "method_type",
                "descriptor": cp_utf8(self.pool, *descriptor_index)?,
            })),
            CpEntry::Dynamic {
                bootstrap_method_attr_index,
                name_and_type_index,
            } => {
                let (name, descriptor) = name_and_type(self.pool, *name_and_type_index)?;
                let bootstrap =
                    self.resolve_bootstrap(*bootstrap_method_attr_index, visiting, depth + 1)?;
                Ok(json!({
                    "type": "dynamic",
                    "name": name,
                    "descriptor": descriptor,
                    "bootstrap": bootstrap,
                }))
            }
            CpEntry::InvokeDynamic {
                bootstrap_method_attr_index,
                name_and_type_index,
            } => {
                let (name, descriptor) = name_and_type(self.pool, *name_and_type_index)?;
                let bootstrap =
                    self.resolve_bootstrap(*bootstrap_method_attr_index, visiting, depth + 1)?;
                Ok(json!({
                    "type": "invoke_dynamic",
                    "name": name,
                    "descriptor": descriptor,
                    "bootstrap": bootstrap,
                }))
            }
            CpEntry::Module { name_index } => Ok(json!({
                "type": "module",
                "name": cp_utf8(self.pool, *name_index)?,
            })),
            CpEntry::Package { name_index } => Ok(json!({
                "type": "package",
                "name": cp_utf8(self.pool, *name_index)?,
            })),
        }
    }

    fn resolve_bootstrap(
        &self,
        bootstrap_index: u16,
        visiting: &mut Vec<u16>,
        depth: usize,
    ) -> Result<Value, String> {
        if depth > MAX_BOOTSTRAP_DEPTH {
            return Err("Java bootstrap method nesting too deep".to_string());
        }
        let bootstrap = self
            .bootstrap_methods
            .get(bootstrap_index as usize)
            .ok_or_else(|| format!("invalid Java bootstrap method index {bootstrap_index}"))?;
        if visiting.contains(&bootstrap_index) {
            return Err("cyclic Java bootstrap method reference".to_string());
        }
        visiting.push(bootstrap_index);
        let method = self.resolve_inner(bootstrap.method_ref, visiting, depth + 1)?;
        let mut arguments = Vec::with_capacity(bootstrap.arguments.len());
        for &argument in &bootstrap.arguments {
            arguments.push(self.resolve_inner(argument, visiting, depth + 1)?);
        }
        visiting.pop();
        Ok(json!({
            "method": method,
            "arguments": arguments,
        }))
    }
}

fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in data {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[derive(Clone)]
enum CpEntry {
    Utf8(String),
    Integer(i32),
    Float(u32),
    Long(i64),
    Double(u64),
    Class(u16),
    String(u16),
    Fieldref {
        class_index: u16,
        name_and_type_index: u16,
    },
    Methodref {
        class_index: u16,
        name_and_type_index: u16,
    },
    InterfaceMethodref {
        class_index: u16,
        name_and_type_index: u16,
    },
    NameAndType {
        name_index: u16,
        descriptor_index: u16,
    },
    MethodHandle {
        reference_kind: u8,
        reference_index: u16,
    },
    MethodType {
        descriptor_index: u16,
    },
    Dynamic {
        bootstrap_method_attr_index: u16,
        name_and_type_index: u16,
    },
    InvokeDynamic {
        bootstrap_method_attr_index: u16,
        name_and_type_index: u16,
    },
    Module {
        name_index: u16,
    },
    Package {
        name_index: u16,
    },
}

struct MethodData {
    access_flags: u16,
    name: String,
    descriptor: String,
    code: Option<CodeData>,
    exceptions: Vec<String>,
    signature: Option<String>,
    annotations: Vec<Value>,
    type_annotations: Vec<Value>,
    parameter_annotations: Vec<Value>,
    annotation_default: Option<Value>,
    method_parameters: Option<Value>,
}

struct CodeData {
    max_stack: u16,
    max_locals: u16,
    bytecode: Vec<u8>,
    exception_table: Vec<RawExceptionEntry>,
    type_annotations: Vec<Value>,
}

struct RawExceptionEntry {
    start_pc: u16,
    end_pc: u16,
    handler_pc: u16,
    catch_type: u16,
}

struct RawBootstrapMethod {
    method_ref: u16,
    arguments: Vec<u16>,
}

struct Reader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn u8(&mut self) -> Result<u8, String> {
        let byte = *self
            .data
            .get(self.position)
            .ok_or_else(|| "truncated Java class".to_string())?;
        self.position += 1;
        Ok(byte)
    }

    fn u16(&mut self) -> Result<u16, String> {
        let bytes = self.bytes(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.bytes(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, String> {
        let bytes = self.bytes(8)?;
        Ok(u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn bytes(&mut self, count: usize) -> Result<&'a [u8], String> {
        let end = self
            .position
            .checked_add(count)
            .ok_or_else(|| "Java class size overflow".to_string())?;
        let slice = self
            .data
            .get(self.position..end)
            .ok_or_else(|| "truncated Java class".to_string())?;
        self.position = end;
        Ok(slice)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/java_class.rs"]
mod tests;
