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
        let mut mapping = Self::default();
        let mut current: Option<String> = None;

        for (line_number, raw) in text.lines().enumerate() {
            if raw.trim().is_empty() || raw.trim_start().starts_with('#') {
                continue;
            }
            if !raw.chars().next().is_some_and(char::is_whitespace) {
                let Some((original, obfuscated)) = raw.split_once(" -> ") else {
                    continue;
                };
                let obfuscated = obfuscated.trim();
                let obfuscated = obfuscated.strip_suffix(':').unwrap_or(obfuscated);
                let (Some(original_descriptor), Some(obfuscated_descriptor)) = (
                    source_name_to_descriptor(original.trim()),
                    source_name_to_descriptor(obfuscated.trim()),
                ) else {
                    continue;
                };
                mapping.classes.insert(
                    obfuscated_descriptor.clone(),
                    ClassMapping {
                        original_descriptor,
                        ..ClassMapping::default()
                    },
                );
                current = Some(obfuscated_descriptor);
                continue;
            }

            let Some(current) = current.as_ref() else {
                continue;
            };
            let Some(entry) = mapping.classes.get_mut(current) else {
                continue;
            };
            let Some((declaration, obfuscated)) = raw.split_once(" -> ") else {
                continue;
            };
            let declaration = strip_line_numbers(declaration.trim());
            let obfuscated = obfuscated.trim();
            if declaration.is_empty() || obfuscated.is_empty() {
                continue;
            }
            if declaration.contains('(') {
                let Some((parameters, return_type, original_name)) =
                    parse_method_declaration(declaration)
                else {
                    continue;
                };
                entry.methods.push(MethodMapping {
                    obfuscated: obfuscated.to_string(),
                    original: original_name,
                    parameters,
                    return_type,
                });
            } else if let Some((field_type, original_name)) = parse_field_declaration(declaration) {
                entry.fields.push(FieldMapping {
                    obfuscated: obfuscated.to_string(),
                    original: original_name,
                    field_type,
                });
            } else {
                let _ = line_number;
            }
        }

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
        let mut candidates = class
            .methods
            .iter()
            .filter(|mapping| mapping.obfuscated == obfuscated_name);
        if let Some(candidate) = candidates.next()
            && candidates.next().is_none()
        {
            return MappedName::original(candidate.original.clone());
        }
        MappedName::fallback(obfuscated_name)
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
        let mut candidates = class
            .fields
            .iter()
            .filter(|mapping| mapping.obfuscated == obfuscated_name);
        if let Some(candidate) = candidates.next()
            && candidates.next().is_none()
        {
            return MappedName::original(candidate.original.clone());
        }
        MappedName::fallback(obfuscated_name)
    }
}

fn strip_line_numbers(mut value: &str) -> &str {
    while let Some(colon) = value.find(':') {
        if !value[..colon].chars().all(|ch| ch.is_ascii_digit()) {
            break;
        }
        value = value[colon + 1..].trim_start();
    }
    value
}

fn parse_method_declaration(declaration: &str) -> Option<(Vec<String>, String, String)> {
    let open = declaration.find('(')?;
    let close = declaration.rfind(')')?;
    if close < open {
        return None;
    }
    let before = declaration[..open].trim();
    let (return_type, name) = before.rsplit_once(' ')?;
    let parameters = declaration[open + 1..close]
        .split(',')
        .map(str::trim)
        .filter(|parameter| !parameter.is_empty())
        .map(source_type_to_descriptor)
        .collect::<Option<Vec<_>>>()?;
    let return_type = source_type_to_descriptor(return_type.trim())?;
    Some((parameters, return_type, name.trim().to_string()))
}

fn parse_field_declaration(declaration: &str) -> Option<(String, String)> {
    let (field_type, name) = declaration.rsplit_once(' ')?;
    Some((
        source_type_to_descriptor(field_type.trim())?,
        name.trim().to_string(),
    ))
}

fn source_name_to_descriptor(name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    if name.starts_with('[') || (name.starts_with('L') && name.ends_with(';')) {
        return Some(name.to_string());
    }
    Some(format!("L{};", name.replace('.', "/")))
}

/// Convert a mapping.txt Java type to a DEX descriptor.
pub fn source_type_to_descriptor(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Some(base) = value.strip_suffix("[]") {
        return Some(format!("[{}", source_type_to_descriptor(base)?));
    }
    let primitive = match value {
        "void" => "V",
        "boolean" => "Z",
        "byte" => "B",
        "char" => "C",
        "short" => "S",
        "int" => "I",
        "long" => "J",
        "float" => "F",
        "double" => "D",
        _ => {
            if value.starts_with('[') || (value.starts_with('L') && value.ends_with(';')) {
                return Some(value.to_string());
            }
            return Some(format!("L{};", value.replace('.', "/")));
        }
    };
    Some(primitive.to_string())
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
