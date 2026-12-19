use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// One member name after applying an optional ProGuard/R8 mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedName {
    pub name: String,
    /// A mapping entry was found.
    pub mapped: bool,
    /// The name still looks obfuscated (no usable mapping entry).
    pub obfuscated: bool,
}

impl MappedName {
    fn original(name: String) -> Self {
        Self {
            name,
            mapped: true,
            obfuscated: false,
        }
    }

    fn fallback(name: &str) -> Self {
        Self {
            name: name.to_string(),
            mapped: false,
            obfuscated: looks_obfuscated_member(name),
        }
    }

    /// An unmapped class descriptor, labeled by its obfuscation heuristic.
    pub fn unmapped(descriptor: &str) -> Self {
        Self {
            name: descriptor.to_string(),
            mapped: false,
            obfuscated: looks_obfuscated_class(descriptor),
        }
    }
}

#[derive(Debug, Clone)]
struct MethodMapping {
    obfuscated: String,
    original: String,
    parameters: Vec<String>,
    return_type: String,
}

#[derive(Debug, Clone)]
struct FieldMapping {
    obfuscated: String,
    original: String,
    field_type: String,
}

#[derive(Debug, Clone, Default)]
struct ClassMapping {
    original_descriptor: String,
    methods: Vec<MethodMapping>,
    fields: Vec<FieldMapping>,
}

/// Consecutive method mapping lines that share the same synthetic line range
/// and obfuscated name. In ProGuard/R8 output, all but the last entry in such
/// a group are inline frames for callees; the last entry is the method that
/// actually exists in the DEX class.
#[derive(Debug)]
struct MethodGroup {
    class_descriptor: String,
    range: Option<String>,
    obfuscated: String,
    entries: Vec<MethodMapping>,
}

/// Parsed ProGuard/R8 `mapping.txt`.
///
/// Keys are DEX descriptors (`La/b/C;`) so lookup does not depend on dotted
/// source names. The parser is deliberately tolerant: unknown indented lines
/// (inline frames, metadata) are ignored.
#[derive(Debug, Clone, Default)]
pub struct ProguardMapping {
    classes: BTreeMap<String, ClassMapping>,
}

impl ProguardMapping {
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path)
            .map_err(|error| format!("cannot read mapping {}: {error}", path.display()))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut mapping = Self::default();
        let mut current: Option<String> = None;
        let mut pending_methods: Option<MethodGroup> = None;

        for raw in text.lines() {
            if raw.trim().is_empty() || raw.trim_start().starts_with('#') {
                continue;
            }
            if !raw.chars().next().is_some_and(char::is_whitespace) {
                flush_method_group(&mut mapping, &mut pending_methods);
                // A malformed class line must never leave the previous class
                // active for the indented lines that follow it.
                current = None;
                let Some((original, obfuscated)) = split_arrow(raw) else {
                    continue;
                };
                let obfuscated = obfuscated.trim_end();
                let obfuscated = obfuscated
                    .strip_suffix(':')
                    .map(str::trim_end)
                    .unwrap_or(obfuscated);
                let (Some(original_descriptor), Some(obfuscated_descriptor)) = (
                    source_name_to_descriptor(original),
                    source_name_to_descriptor(obfuscated),
                ) else {
                    continue;
                };
                mapping
                    .classes
                    .entry(obfuscated_descriptor.clone())
                    .and_modify(|class| {
                        if class.original_descriptor.is_empty() {
                            class.original_descriptor = original_descriptor.clone();
                        }
                    })
                    .or_insert_with(|| ClassMapping {
                        original_descriptor,
                        ..ClassMapping::default()
                    });
                current = Some(obfuscated_descriptor);
                continue;
            }

            let Some(current) = current.as_ref() else {
                continue;
            };
            let Some((declaration, obfuscated)) = split_arrow(raw) else {
                flush_method_group(&mut mapping, &mut pending_methods);
                continue;
            };
            let obfuscated = obfuscated.trim();
            if !valid_member_name(obfuscated) {
                flush_method_group(&mut mapping, &mut pending_methods);
                continue;
            }
            let (range_key, declaration) = strip_line_numbers(declaration.trim());
            let declaration = declaration.trim();
            if declaration.is_empty() {
                flush_method_group(&mut mapping, &mut pending_methods);
                continue;
            }
            if declaration.contains('(') {
                let Some((parameters, return_type, original_name)) =
                    parse_method_declaration(declaration)
                else {
                    flush_method_group(&mut mapping, &mut pending_methods);
                    continue;
                };
                let method = MethodMapping {
                    obfuscated: obfuscated.to_string(),
                    original: original_name,
                    parameters,
                    return_type,
                };
                let continues_group = pending_methods.as_ref().is_some_and(|group| {
                    group.class_descriptor == *current
                        && group.range.is_some()
                        && group.range == range_key
                        && group.obfuscated == obfuscated
                });
                if continues_group {
                    if let Some(group) = pending_methods.as_mut() {
                        group.entries.push(method);
                    }
                } else {
                    flush_method_group(&mut mapping, &mut pending_methods);
                    pending_methods = Some(MethodGroup {
                        class_descriptor: current.clone(),
                        range: range_key,
                        obfuscated: obfuscated.to_string(),
                        entries: vec![method],
                    });
                }
            } else if let Some((field_type, original_name)) = parse_field_declaration(declaration) {
                flush_method_group(&mut mapping, &mut pending_methods);
                if let Some(entry) = mapping.classes.get_mut(current) {
                    push_field(
                        entry,
                        FieldMapping {
                            obfuscated: obfuscated.to_string(),
                            original: original_name,
                            field_type,
                        },
                    );
                }
            } else {
                flush_method_group(&mut mapping, &mut pending_methods);
            }
        }

        flush_method_group(&mut mapping, &mut pending_methods);
        Ok(mapping)
    }

    pub fn is_empty(&self) -> bool {
        self.classes.is_empty()
    }

    /// Translate a DEX type descriptor through the class mapping.
    pub fn map_descriptor(&self, descriptor: &str) -> String {
        if let Some(mapped) = self.map_class_descriptor(descriptor) {
            return mapped.to_string();
        }
        if let Some(inner) = descriptor.strip_prefix('[') {
            return format!("[{}", self.map_descriptor(inner));
        }
        descriptor.to_string()
    }

    /// Return the original descriptor for an obfuscated class descriptor.
    pub fn map_class_descriptor(&self, descriptor: &str) -> Option<&str> {
        self.classes
            .get(descriptor)
            .map(|class| class.original_descriptor.as_str())
    }

    pub fn class_name(&self, descriptor: &str) -> MappedName {
        match self.map_class_descriptor(descriptor) {
            Some(original) => MappedName::original(original.to_string()),
            None => MappedName {
                name: descriptor.to_string(),
                mapped: false,
                obfuscated: looks_obfuscated_class(descriptor),
            },
        }
    }

    pub fn method_name(
        &self,
        class_descriptor: &str,
        obfuscated_name: &str,
        parameters: &[String],
        return_type: &str,
    ) -> MappedName {
        let Some(class) = self.classes.get(class_descriptor) else {
            return MappedName::fallback(obfuscated_name);
        };
        let parameters: Vec<String> = parameters
            .iter()
            .map(|parameter| self.map_descriptor(parameter))
            .collect();
        let return_type = self.map_descriptor(return_type);
        let exact = class.methods.iter().find(|mapping| {
            mapping.obfuscated == obfuscated_name
                && mapping.parameters == parameters
                && mapping.return_type == return_type
        });
        if let Some(mapping) = exact {
            return MappedName::original(mapping.original.clone());
        }
        match unambiguous_original(
            class
                .methods
                .iter()
                .filter(|mapping| mapping.obfuscated == obfuscated_name)
                .map(|mapping| mapping.original.as_str()),
        ) {
            Some(original) => MappedName::original(original.to_string()),
            None => MappedName::fallback(obfuscated_name),
        }
    }

    pub fn field_name(
        &self,
        class_descriptor: &str,
        obfuscated_name: &str,
        field_type: &str,
    ) -> MappedName {
        let Some(class) = self.classes.get(class_descriptor) else {
            return MappedName::fallback(obfuscated_name);
        };
        let field_type = self.map_descriptor(field_type);
        if let Some(mapping) = class.fields.iter().find(|mapping| {
            mapping.obfuscated == obfuscated_name && mapping.field_type == field_type
        }) {
            return MappedName::original(mapping.original.clone());
        }
        match unambiguous_original(
            class
                .fields
                .iter()
                .filter(|mapping| mapping.obfuscated == obfuscated_name)
                .map(|mapping| mapping.original.as_str()),
        ) {
            Some(original) => MappedName::original(original.to_string()),
            None => MappedName::fallback(obfuscated_name),
        }
    }
}

fn flush_method_group(mapping: &mut ProguardMapping, pending: &mut Option<MethodGroup>) {
    let Some(group) = pending.take() else {
        return;
    };
    let MethodGroup {
        class_descriptor,
        entries,
        ..
    } = group;
    let Some(method) = entries.into_iter().last() else {
        return;
    };
    if let Some(class) = mapping.classes.get_mut(&class_descriptor) {
        push_method(class, method);
    }
}

fn push_method(class: &mut ClassMapping, method: MethodMapping) {
    let duplicate = class.methods.iter().any(|existing| {
        existing.obfuscated == method.obfuscated
            && existing.original == method.original
            && existing.parameters == method.parameters
            && existing.return_type == method.return_type
    });
    if !duplicate {
        class.methods.push(method);
    }
}

fn push_field(class: &mut ClassMapping, field: FieldMapping) {
    let duplicate = class.fields.iter().any(|existing| {
        existing.obfuscated == field.obfuscated
            && existing.original == field.original
            && existing.field_type == field.field_type
    });
    if !duplicate {
        class.fields.push(field);
    }
}

fn unambiguous_original<'a>(mut originals: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let first = originals.next()?;
    originals.all(|original| original == first).then_some(first)
}

fn split_arrow(line: &str) -> Option<(&str, &str)> {
    let (left, right) = line.split_once("->")?;
    let left = left.trim();
    let right = right.trim();
    if left.is_empty() || right.is_empty() {
        return None;
    }
    Some((left, right))
}

fn valid_member_name(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '(' | ')' | ',' | ';'))
}

fn valid_source_class_name(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '[' | ']' | ';' | '(' | ')' | ',' | ':'))
}

fn valid_class_descriptor(value: &str) -> bool {
    let Some(inner) = value.strip_prefix('L') else {
        return false;
    };
    let Some(body) = inner.strip_suffix(';') else {
        return false;
    };
    !body.is_empty()
        && !body
            .chars()
            .any(|ch| matches!(ch, ';' | '[' | ']' | '(' | ')' | ','))
}

fn valid_raw_descriptor(value: &str) -> bool {
    if value.is_empty()
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '(' | ')' | ','))
    {
        return false;
    }
    let mut rest = value;
    let mut dimensions = 0usize;
    while let Some(next) = rest.strip_prefix('[') {
        dimensions += 1;
        if dimensions > 255 {
            return false;
        }
        rest = next;
    }
    if dimensions == 0 {
        return valid_class_descriptor(rest);
    }
    matches!(rest, "Z" | "B" | "S" | "C" | "I" | "J" | "F" | "D") || valid_class_descriptor(rest)
}

fn strip_line_numbers(value: &str) -> (Option<String>, &str) {
    let mut value = value;
    let mut segments: Vec<&str> = Vec::new();
    while let Some(colon) = value.find(':') {
        let digits = &value[..colon];
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            break;
        }
        segments.push(digits);
        value = value[colon + 1..].trim_start();
    }
    let range = if segments.is_empty() {
        None
    } else {
        Some(segments.join(":"))
    };
    (range, value)
}

fn parse_method_declaration(declaration: &str) -> Option<(Vec<String>, String, String)> {
    let open = declaration.find('(')?;
    let close = declaration.rfind(')')?;
    if close < open {
        return None;
    }
    let suffix = declaration[close + 1..].trim();
    if !suffix.is_empty() {
        let suffix = suffix.strip_prefix(':')?;
        let valid_suffix = !suffix.is_empty()
            && !suffix
                .split(':')
                .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()));
        if !valid_suffix {
            return None;
        }
    }
    let before = declaration[..open].trim();
    let (return_type, raw_name) = before.rsplit_once(char::is_whitespace)?;
    let return_type = return_type.trim();
    let raw_name = raw_name.trim();
    if return_type.is_empty() || raw_name.is_empty() || return_type.chars().any(char::is_whitespace)
    {
        return None;
    }
    // Inline frames may qualify the original method with its declaring class.
    let name = raw_name.rsplit('.').next().unwrap_or(raw_name);
    if !valid_member_name(name) {
        return None;
    }
    let parameters = declaration[open + 1..close]
        .split(',')
        .map(str::trim)
        .filter(|parameter| !parameter.is_empty())
        .map(source_type_to_descriptor)
        .collect::<Option<Vec<_>>>()?;
    let return_type = source_type_to_descriptor(return_type)?;
    Some((parameters, return_type, name.to_string()))
}

fn parse_field_declaration(declaration: &str) -> Option<(String, String)> {
    let (field_type, name) = declaration.rsplit_once(char::is_whitespace)?;
    let name = name.trim();
    if !valid_member_name(name) {
        return None;
    }
    Some((source_type_to_descriptor(field_type)?, name.to_string()))
}

fn source_name_to_descriptor(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_whitespace) {
        return None;
    }
    if name.starts_with('[') || (name.starts_with('L') && name.ends_with(';')) {
        return valid_raw_descriptor(name).then(|| name.to_string());
    }
    if !valid_source_class_name(name) {
        return None;
    }
    Some(format!("L{};", name.replace('.', "/")))
}

/// Convert a mapping.txt Java type to a DEX descriptor.
pub fn source_type_to_descriptor(value: &str) -> Option<String> {
    let mut value = value.trim();
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        return None;
    }
    let mut dimensions = 0usize;
    while let Some(base) = value.strip_suffix("[]") {
        dimensions += 1;
        if dimensions > 255 || base.is_empty() {
            return None;
        }
        value = base;
    }
    let mut descriptor = match value {
        "void" => "V".to_string(),
        "boolean" => "Z".to_string(),
        "byte" => "B".to_string(),
        "char" => "C".to_string(),
        "short" => "S".to_string(),
        "int" => "I".to_string(),
        "long" => "J".to_string(),
        "float" => "F".to_string(),
        "double" => "D".to_string(),
        _ => source_name_to_descriptor(value)?,
    };
    if dimensions > 0 {
        descriptor = format!("{}{descriptor}", "[".repeat(dimensions));
    }
    Some(descriptor)
}

pub fn looks_obfuscated_class(descriptor: &str) -> bool {
    let Some(inner) = descriptor
        .strip_prefix('L')
        .and_then(|value| value.strip_suffix(';'))
    else {
        return false;
    };
    let last = inner.rsplit('/').next().unwrap_or(inner);
    let last = last.rsplit('$').next().unwrap_or(last);
    !last.is_empty()
        && last.len() <= 3
        && last
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        && last.chars().any(|ch| ch.is_ascii_lowercase())
}

pub fn looks_obfuscated_member(name: &str) -> bool {
    !name.is_empty()
        && ((name.len() <= 2
            && name
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit()))
            || name.starts_with("lambda$")
            || name.starts_with("access$")
            || name.starts_with("-$$")
            || name.contains("$$ExternalSynthetic"))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/mapping.rs"]
mod tests;
