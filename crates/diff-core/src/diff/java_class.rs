use serde_json::{Map, Value, json};

const MAGIC: u32 = 0xcafe_babe;
const MAX_BOOTSTRAP_DEPTH: usize = 64;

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
                _ => {}
            }
        }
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
                _ => {}
            }
        }
        method_data.push(MethodData {
            access_flags: access,
            name,
            descriptor,
            code,
            exceptions,
            signature,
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
    for _ in 0..class_attribute_count {
        let (attribute_name, payload) = read_attribute(&mut reader, &constant_pool)?;
        match attribute_name.as_str() {
            "Signature" => {
                let mut attr = Reader::new(payload);
                let signature_index = attr.u16()?;
                ensure_exhausted(&attr, "Signature")?;
                class_signature = Some(cp_utf8(&constant_pool, signature_index)?);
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
                json!({
                    "size": code_data.bytecode.len(),
                    "digest": format!("{:016x}", digest),
                    "max_stack": code_data.max_stack,
                    "max_locals": code_data.max_locals,
                    "exception_table": exception_table,
                })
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
    for _ in 0..nested_attribute_count {
        read_attribute(&mut reader, constant_pool)?;
    }
    ensure_exhausted(&reader, "Code")?;
    Ok(CodeData {
        max_stack,
        max_locals,
        bytecode,
        exception_table,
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
}

struct CodeData {
    max_stack: u16,
    max_locals: u16,
    bytecode: Vec<u8>,
    exception_table: Vec<RawExceptionEntry>,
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
