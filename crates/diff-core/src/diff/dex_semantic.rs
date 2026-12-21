use crate::diff::mapping::{MappedName, ProguardMapping, looks_obfuscated_member};
use droidsaw_dex::DexFile;
use droidsaw_dex::annotation::{AnnotationItem, EncodedAnnotation, EncodedValue};
use droidsaw_dex::decode::{PoolIndex, parse_class_data, parse_code_item};
use droidsaw_dex::ids::{ClassDefItem, FieldIdx, MethodIdx, ProtoIdx, TypeIdx};
use droidsaw_dex::opcodes::Opcode;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

const SYNTHETIC_FLAG: u32 = 0x1000;

#[derive(Debug, Clone)]
pub struct MethodBody {
    pub lines: Vec<String>,
    pub calls: BTreeSet<String>,
    pub blocks: Vec<String>,
    pub hash: String,
    pub lambdas: Vec<LambdaSite>,
}

#[derive(Debug, Clone)]
pub struct LambdaSite {
    pub implementation: String,
    pub bootstrap: String,
}

#[derive(Debug, Clone)]
pub struct MethodSemantics {
    pub key: String,
    pub display: String,
    pub mapped: bool,
    pub obfuscated: bool,
    pub synthetic: bool,
    pub access_flags: u32,
    pub signature: String,
    pub raw_reference: String,
    pub annotations: Vec<String>,
    pub parameter_annotations: Vec<Vec<String>>,
    pub body: Option<MethodBody>,
}

#[derive(Debug, Clone)]
pub struct FieldSemantics {
    pub key: String,
    pub display: String,
    pub mapped: bool,
    pub obfuscated: bool,
    pub field_type: String,
    pub access_flags: u32,
    /// Initial value of a static field, with constants resolved through the
    /// DEX pools so pool reordering does not look like a value change.
    pub static_value: Option<String>,
    pub annotations: Vec<String>,
}

/// Stable identity for an anonymous/local class. The compiler-generated
/// descriptor (`Outer$1`) is deliberately absent: the enclosing class, the
/// enclosing method and the instantiation ordinal are enough to recognize the
/// same declaration across rebuilds and obfuscation passes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnclosingIdentity {
    pub outer: String,
    pub method: String,
    pub ordinal: usize,
}

#[derive(Debug, Clone)]
pub struct ClassSemantics {
    pub descriptor: String,
    pub key: String,
    pub display: String,
    pub mapped: bool,
    pub obfuscated: bool,
    pub access_flags: u32,
    /// ACC_SYNTHETIC on the class definition (compiler/R8-generated class).
    pub synthetic: bool,
    pub superclass: Option<String>,
    pub interfaces: Vec<String>,
    pub structure_key: String,
    pub fields: BTreeMap<String, FieldSemantics>,
    pub methods: BTreeMap<String, MethodSemantics>,
    pub annotations: Vec<String>,
    pub enclosing: Option<EnclosingIdentity>,
    pub malformed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct DexSemanticModel {
    pub classes: BTreeMap<String, ClassSemantics>,
    /// Final stable key for each class descriptor, including anonymous-class
    /// keys that replace compiler-generated `$1` names.
    pub keys_by_descriptor: BTreeMap<String, String>,
}

impl DexSemanticModel {
    pub fn build(bytes: &[u8], mapping: Option<&ProguardMapping>) -> Result<Self, String> {
        let dex = DexFile::parse(bytes, None).map_err(|error| format!("DEX parse: {error:?}"))?;
        Self::build_from_dex(&dex, bytes, mapping)
    }

    pub fn build_from_dex(
        dex: &DexFile,
        bytes: &[u8],
        mapping: Option<&ProguardMapping>,
    ) -> Result<Self, String> {
        let mut built = Vec::with_capacity(dex.class_defs.len());
        for class_def in &dex.class_defs {
            let descriptor = dex
                .get_type_descriptor(class_def.class_idx)
                .unwrap_or("L?;")
                .to_string();
            let class_name = mapping
                .map(|mapping| mapping.class_name(&descriptor))
                .unwrap_or_else(|| MappedName::unmapped(&descriptor));
            let key = class_name.name.clone();
            let superclass = class_def
                .superclass_idx
                .and_then(|index| dex.get_type_descriptor(index).ok())
                .map(|descriptor| map_descriptor(mapping, descriptor));
            let interfaces = dex
                .type_lists
                .get(&class_def.interfaces_off)
                .map(|types| {
                    types
                        .iter()
                        .filter_map(|index| dex.get_type_descriptor(*index).ok())
                        .map(|descriptor| map_descriptor(mapping, descriptor))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let mut malformed = false;
            let class_data = if class_def.class_data_off == 0 {
                None
            } else {
                match parse_class_data(bytes, class_def.class_data_off) {
                    Ok(data) => Some(data),
                    Err(_) => {
                        malformed = true;
                        None
                    }
                }
            };
            if class_def.annotations_off != 0
                && !dex.annotations.contains_key(&class_def.annotations_off)
            {
                malformed = true;
            }
            if class_def.static_values_off != 0
                && !dex
                    .encoded_arrays
                    .contains_key(&class_def.static_values_off)
            {
                malformed = true;
            }

            let directory = dex.annotations.get(&class_def.annotations_off);
            let class_annotations = directory
                .map(|directory| {
                    annotation_set_summaries(dex, directory.class_annotations_off, mapping)
                })
                .unwrap_or_default();
            let mut field_annotations_by_idx: BTreeMap<u32, Vec<String>> = BTreeMap::new();
            let mut method_annotations_by_idx: BTreeMap<u32, Vec<String>> = BTreeMap::new();
            let mut parameter_annotations_by_idx: BTreeMap<u32, Vec<Vec<String>>> = BTreeMap::new();
            if let Some(directory) = directory {
                for entry in &directory.fields {
                    field_annotations_by_idx.insert(
                        entry.field_idx.0,
                        annotation_set_summaries(dex, entry.annotations_off, mapping),
                    );
                }
                for entry in &directory.methods {
                    method_annotations_by_idx.insert(
                        entry.method_idx.0,
                        annotation_set_summaries(dex, entry.annotations_off, mapping),
                    );
                }
                for entry in &directory.parameters {
                    let mut sets = if entry.annotations_off == 0 {
                        Vec::new()
                    } else if let Some(offsets) =
                        dex.annotation_set_ref_lists.get(&entry.annotations_off)
                    {
                        offsets
                            .iter()
                            .map(|offset| annotation_set_summaries(dex, *offset, mapping))
                            .collect::<Vec<_>>()
                    } else {
                        malformed = true;
                        vec![vec!["<missing-annotation-ref-list>".to_string()]]
                    };
                    while sets.last().is_some_and(Vec::is_empty) {
                        sets.pop();
                    }
                    parameter_annotations_by_idx.insert(entry.method_idx.0, sets);
                }
            }

            let mut fields = BTreeMap::new();
            let mut methods = BTreeMap::new();
            if let Some(class_data) = class_data {
                let static_values = dex
                    .encoded_arrays
                    .get(&class_def.static_values_off)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                for (position, encoded) in class_data.static_fields.iter().enumerate() {
                    if let Some(field) = build_field(
                        dex,
                        encoded,
                        static_values.get(position),
                        mapping,
                        field_annotations_by_idx
                            .get(&encoded.field_idx.0)
                            .cloned()
                            .unwrap_or_default(),
                    ) {
                        fields.insert(field.key.clone(), field);
                    }
                }
                for encoded in &class_data.instance_fields {
                    if let Some(field) = build_field(
                        dex,
                        encoded,
                        None,
                        mapping,
                        field_annotations_by_idx
                            .get(&encoded.field_idx.0)
                            .cloned()
                            .unwrap_or_default(),
                    ) {
                        fields.insert(field.key.clone(), field);
                    }
                }
                for encoded in class_data
                    .direct_methods
                    .iter()
                    .chain(class_data.virtual_methods.iter())
                {
                    if let Some(method) = build_method(
                        dex,
                        bytes,
                        encoded.method_idx,
                        encoded.access_flags,
                        encoded.code_off,
                        mapping,
                        MethodAnnotations {
                            annotations: method_annotations_by_idx
                                .get(&encoded.method_idx.0)
                                .cloned()
                                .unwrap_or_default(),
                            parameter_annotations: parameter_annotations_by_idx
                                .get(&encoded.method_idx.0)
                                .cloned()
                                .unwrap_or_default(),
                        },
                    ) {
                        methods.insert(method.key.clone(), method);
                    }
                }
            }

            // Pass 2: replace synthetic lambda names with stable enclosing
            // method + bootstrap + ordinal keys. Without a mapping the class
            // name may change across builds, so use a structural outer-class
            // fingerprint instead of the obfuscated descriptor.
            let base_structure = structure_key(
                class_def.access_flags,
                &superclass,
                &interfaces,
                &fields,
                &methods,
                malformed,
            );
            let outer_id = if class_name.mapped {
                class_name.name.clone()
            } else {
                format!("class:{}", &hex_digest(base_structure.as_bytes())[..16])
            };
            let mut lambda_keys: BTreeMap<String, String> = BTreeMap::new();
            for method in methods.values() {
                if let Some(body) = &method.body {
                    for (ordinal, site) in body.lambdas.iter().enumerate() {
                        lambda_keys
                            .entry(site.implementation.clone())
                            .or_insert_with(|| {
                                lambda_key(&outer_id, &method.key, ordinal, &site.bootstrap)
                            });
                    }
                }
            }
            for method in methods.values_mut() {
                if method.synthetic
                    && let Some(stable) = lambda_keys.get(&method.raw_reference)
                {
                    method.key = stable.clone();
                }
            }
            // Rebuild after lambda re-keying so the map key matches the new
            // stable key.
            let methods: BTreeMap<String, MethodSemantics> = methods
                .into_values()
                .map(|method| (method.key.clone(), method))
                .collect();

            let structure_key = structure_key(
                class_def.access_flags,
                &superclass,
                &interfaces,
                &fields,
                &methods,
                malformed,
            );
            built.push(ClassSemantics {
                descriptor,
                key,
                display: class_name.name,
                mapped: class_name.mapped,
                obfuscated: class_name.obfuscated,
                access_flags: class_def.access_flags,
                synthetic: class_def.access_flags & SYNTHETIC_FLAG != 0,
                superclass,
                interfaces,
                structure_key,
                fields,
                methods,
                annotations: class_annotations,
                enclosing: None,
                malformed,
            });
        }

        let outer_identities: BTreeMap<String, String> = built
            .iter()
            .map(|class| (class.descriptor.clone(), outer_identity(class)))
            .collect();
        let class_info: BTreeMap<String, ClassIdentityInfo> = built
            .iter()
            .map(|class| {
                (
                    class.descriptor.clone(),
                    ClassIdentityInfo {
                        structure_key: class.structure_key.clone(),
                        capture_key: capture_key(class),
                    },
                )
            })
            .collect();
        let enclosing = enclosing_identities(dex, mapping, &outer_identities, &class_info);

        // Sort before assigning collision suffixes so definition order cannot
        // change keys when two classes resolve to the same name.
        built.sort_by(|left, right| left.descriptor.cmp(&right.descriptor));
        let mut classes = BTreeMap::new();
        let mut keys_by_descriptor = BTreeMap::new();
        for mut class in built {
            if let Some(identity) = enclosing.get(&class.descriptor) {
                class.key = enclosing_key(identity);
                class.enclosing = Some(identity.clone());
            }
            let mut key = class.key.clone();
            if classes.contains_key(&key) {
                key = format!("{key}#{}", class.descriptor);
                class.key = key.clone();
            }
            keys_by_descriptor.insert(class.descriptor.clone(), key.clone());
            classes.insert(key, class);
        }
        Ok(Self {
            classes,
            keys_by_descriptor,
        })
    }

    pub fn structural_matches(&self, other: &Self) -> Vec<(String, String)> {
        let mut right_by_structure: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (key, class) in &other.classes {
            // A class whose key also exists on the left is already paired by
            // exact name and must not be offered as a rename candidate.
            if self.classes.contains_key(key) {
                continue;
            }
            right_by_structure
                .entry(class.structure_key.as_str())
                .or_default()
                .push(key);
        }
        let mut used_right: BTreeSet<&str> = BTreeSet::new();
        let mut pairs = Vec::new();
        for (left_key, left) in &self.classes {
            if other.classes.contains_key(left_key) {
                continue;
            }
            let Some(candidates) = right_by_structure.get(left.structure_key.as_str()) else {
                continue;
            };
            let available: Vec<&str> = candidates
                .iter()
                .copied()
                .filter(|key| !used_right.contains(key))
                .collect();
            if available.len() == 1 {
                used_right.insert(available[0]);
                pairs.push((left_key.clone(), available[0].to_string()));
            }
        }
        pairs
    }
}

const ENCLOSING_CLASS: &str = "Ldalvik/annotation/EnclosingClass;";
const ENCLOSING_METHOD: &str = "Ldalvik/annotation/EnclosingMethod;";
const INNER_CLASS: &str = "Ldalvik/annotation/InnerClass;";

struct ClassIdentityInfo {
    structure_key: String,
    capture_key: String,
}

struct EnclosingCandidate {
    descriptor: String,
    outer_descriptor: String,
    method: String,
    /// Address of the `new-instance` in the annotated enclosing method.
    site: Option<u32>,
    /// Stable method reference plus address when the class is instantiated by
    /// another method of the outer class.
    fallback_site: Option<(String, u32)>,
    structure_key: String,
    capture_key: String,
    class_index: usize,
}

fn outer_identity(class: &ClassSemantics) -> String {
    if class.mapped {
        class.display.clone()
    } else {
        format!(
            "class:{}",
            &hex_digest(class.structure_key.as_bytes())[..16]
        )
    }
}

/// Fields synthesized to capture the enclosing instance or local values are a
/// stable discriminator between anonymous classes with identical methods.
/// Field names are deliberately excluded because they are compiler-generated.
fn capture_key(class: &ClassSemantics) -> String {
    let mut captures: Vec<String> = class
        .fields
        .values()
        .filter(|field| field.access_flags & SYNTHETIC_FLAG != 0)
        .map(|field| format!("{}:0x{:x}", field.field_type, field.access_flags))
        .collect();
    captures.sort();
    captures.join(",")
}

fn class_annotation<'a>(
    dex: &'a DexFile,
    class_def: &ClassDefItem,
    descriptor: &str,
) -> Option<&'a EncodedAnnotation> {
    let directory = dex.annotations.get(&class_def.annotations_off)?;
    let offsets = dex.annotation_sets.get(&directory.class_annotations_off)?;
    offsets.iter().find_map(|offset| {
        let item = dex.annotation_items.get(offset)?;
        (dex.get_type_descriptor(item.annotation.type_idx).ok() == Some(descriptor))
            .then_some(&item.annotation)
    })
}

fn annotation_element<'a>(
    dex: &DexFile,
    annotation: &'a EncodedAnnotation,
    name: &str,
) -> Option<&'a EncodedValue> {
    annotation
        .elements
        .iter()
        .find_map(|(index, value)| (dex.get_string(*index).ok() == Some(name)).then_some(value))
}

fn enclosing_identities(
    dex: &DexFile,
    mapping: Option<&ProguardMapping>,
    outer_identities: &BTreeMap<String, String>,
    class_info: &BTreeMap<String, ClassIdentityInfo>,
) -> BTreeMap<String, EnclosingIdentity> {
    let method_codes = method_code_map(dex);
    let fallback_sites = outer_instantiation_sites(dex, &method_codes, mapping);
    let mut groups: BTreeMap<(String, String), Vec<EnclosingCandidate>> = BTreeMap::new();
    for (class_index, class_def) in dex.class_defs.iter().enumerate() {
        let Some(candidate) = enclosing_candidate(
            dex,
            class_def,
            class_index,
            mapping,
            &method_codes,
            &fallback_sites,
            class_info,
        ) else {
            continue;
        };
        groups
            .entry((candidate.outer_descriptor.clone(), candidate.method.clone()))
            .or_default()
            .push(candidate);
    }

    let mut identities = BTreeMap::new();
    for ((outer_descriptor, method), mut candidates) in groups {
        order_candidates(&mut candidates);
        let outer = outer_identities
            .get(&outer_descriptor)
            .cloned()
            .unwrap_or(outer_descriptor);
        for (ordinal, candidate) in candidates.into_iter().enumerate() {
            identities.insert(
                candidate.descriptor,
                EnclosingIdentity {
                    outer: outer.clone(),
                    method: method.clone(),
                    ordinal,
                },
            );
        }
    }
    identities
}

/// Order anonymous classes by stable evidence, never by definition order when
/// anything else can distinguish them. The `new-instance` address in the
/// enclosing method is strongest, followed by the same information from another
/// method of the outer class, then class structure and captured fields. Class
/// definition order is only the final tie-breaker for truly identical classes.
fn order_candidates(candidates: &mut [EnclosingCandidate]) {
    candidates.sort_by(|left, right| {
        left.site
            .is_none()
            .cmp(&right.site.is_none())
            .then_with(|| {
                left.site
                    .unwrap_or(u32::MAX)
                    .cmp(&right.site.unwrap_or(u32::MAX))
            })
            .then_with(|| left.fallback_site.cmp(&right.fallback_site))
            .then_with(|| left.structure_key.cmp(&right.structure_key))
            .then_with(|| left.capture_key.cmp(&right.capture_key))
            .then_with(|| left.descriptor.cmp(&right.descriptor))
            .then_with(|| left.class_index.cmp(&right.class_index))
    });
}

fn enclosing_candidate(
    dex: &DexFile,
    class_def: &ClassDefItem,
    class_index: usize,
    mapping: Option<&ProguardMapping>,
    method_codes: &BTreeMap<u32, &droidsaw_dex::decode::CodeItem>,
    fallback_sites: &BTreeMap<(String, u32), (String, u32)>,
    class_info: &BTreeMap<String, ClassIdentityInfo>,
) -> Option<EnclosingCandidate> {
    let descriptor = dex
        .get_type_descriptor(class_def.class_idx)
        .ok()?
        .to_string();
    let enclosing_method_annotation = class_annotation(dex, class_def, ENCLOSING_METHOD);
    let enclosing_class_annotation = class_annotation(dex, class_def, ENCLOSING_CLASS);
    let inner_class_annotation = class_annotation(dex, class_def, INNER_CLASS);

    let enclosing_method = enclosing_method_annotation.and_then(|annotation| {
        match annotation_element(dex, annotation, "value") {
            Some(EncodedValue::Method(index)) => Some(*index),
            _ => None,
        }
    });
    let enclosing_class =
        enclosing_class_annotation.and_then(|annotation| {
            match annotation_element(dex, annotation, "value") {
                Some(EncodedValue::Type(index)) => {
                    dex.get_type_descriptor(*index).ok().map(str::to_string)
                }
                _ => None,
            }
        });
    let anonymous_inner = inner_class_annotation
        .and_then(|annotation| annotation_element(dex, annotation, "name"))
        .is_some_and(|value| matches!(value, EncodedValue::Null));
    if enclosing_method_annotation.is_none() && !(anonymous_inner && enclosing_class.is_some()) {
        return None;
    }

    let outer_descriptor = enclosing_method
        .and_then(|index| dex.methods.get(index.0 as usize))
        .and_then(|method| dex.get_type_descriptor(method.class_idx).ok())
        .map(str::to_string)
        .or(enclosing_class)?;
    let method = match enclosing_method {
        Some(index) => method_reference(dex, index, mapping)
            .and_then(|reference| {
                reference
                    .split_once("->")
                    .map(|(_, member)| member.to_string())
            })
            .unwrap_or_else(|| format!("method#{}", index.0)),
        None => "<initializer>".to_string(),
    };
    let site = enclosing_method
        .and_then(|index| new_instance_site(method_codes, index, class_def.class_idx));
    let fallback_site = if site.is_none() {
        fallback_sites
            .get(&(outer_descriptor.clone(), class_def.class_idx.0))
            .cloned()
    } else {
        None
    };
    let info = class_info.get(&descriptor);
    Some(EnclosingCandidate {
        descriptor,
        outer_descriptor,
        method,
        site,
        fallback_site,
        structure_key: info
            .map(|info| info.structure_key.clone())
            .unwrap_or_default(),
        capture_key: info
            .map(|info| info.capture_key.clone())
            .unwrap_or_default(),
        class_index,
    })
}

fn new_instance_site(
    method_codes: &BTreeMap<u32, &droidsaw_dex::decode::CodeItem>,
    method_idx: MethodIdx,
    class_idx: TypeIdx,
) -> Option<u32> {
    let code = method_codes.get(&method_idx.0)?;
    code.instructions
        .iter()
        .filter(|instruction| instruction.op == Opcode::NewInstance)
        .filter(|instruction| {
            matches!(
                instruction.pool_idx,
                Some(PoolIndex::Type(index)) if index == class_idx
            )
        })
        .map(|instruction| instruction.addr)
        .min()
}

/// Fallback instantiation sites when the annotated enclosing method does not
/// contain the `new-instance` itself (for example, the class is created by a
/// factory or static initializer in the outer class). The method reference is
/// used instead of a method index so pool reordering does not change the order.
/// Scanning all code once also keeps this linear for DEX files with many
/// anonymous classes.
fn outer_instantiation_sites(
    dex: &DexFile,
    method_codes: &BTreeMap<u32, &droidsaw_dex::decode::CodeItem>,
    mapping: Option<&ProguardMapping>,
) -> BTreeMap<(String, u32), (String, u32)> {
    let mut sites: BTreeMap<(String, u32), (String, u32)> = BTreeMap::new();
    for (method_index, code) in method_codes {
        let Some(method) = dex.methods.get(*method_index as usize) else {
            continue;
        };
        let Ok(outer_descriptor) = dex.get_type_descriptor(method.class_idx) else {
            continue;
        };
        let reference = method_reference(dex, MethodIdx(*method_index), mapping)
            .unwrap_or_else(|| format!("method#{method_index}"));
        for instruction in &code.instructions {
            if instruction.op != Opcode::NewInstance {
                continue;
            }
            let Some(PoolIndex::Type(class_idx)) = instruction.pool_idx else {
                continue;
            };
            let key = (outer_descriptor.to_string(), class_idx.0);
            let candidate = (reference.clone(), instruction.addr);
            match sites.get_mut(&key) {
                Some(current) if candidate < *current => *current = candidate,
                Some(_) => {}
                None => {
                    sites.insert(key, candidate);
                }
            }
        }
    }
    sites
}

fn method_code_map(dex: &DexFile) -> BTreeMap<u32, &droidsaw_dex::decode::CodeItem> {
    let mut methods = BTreeMap::new();
    for class_def in &dex.class_defs {
        let Some(class_data) = dex.class_datas.get(&class_def.class_data_off) else {
            continue;
        };
        for encoded in class_data
            .direct_methods
            .iter()
            .chain(class_data.virtual_methods.iter())
        {
            if let Some(code) = dex.code_items.get(&encoded.code_off) {
                methods.entry(encoded.method_idx.0).or_insert(code);
            }
        }
    }
    methods
}

pub(crate) fn enclosing_key(identity: &EnclosingIdentity) -> String {
    format!(
        "enclosing:{}:{}:{}",
        identity.outer, identity.method, identity.ordinal
    )
}

impl ClassSemantics {
    /// Android resource holder classes (`R`, `R$id`, `R$string`, ...). Their
    /// fields are generated integer IDs that change on almost every rebuild.
    pub fn is_resource_class(&self) -> bool {
        is_resource_name(&self.descriptor) || (self.mapped && is_resource_name(&self.display))
    }

    /// Compiler/R8/Kotlin-generated classes that are rarely useful in a review
    /// diff: resource holders, ACC_SYNTHETIC classes, and synthetic lambda /
    /// trampoline name patterns.
    pub fn is_generated_class(&self) -> bool {
        self.is_resource_class()
            || self.synthetic
            || is_generated_class_name(&self.descriptor)
            || (self.mapped && is_generated_class_name(&self.display))
    }

    pub fn equivalent(&self, other: &Self) -> bool {
        if self.access_flags != other.access_flags
            || self.superclass != other.superclass
            || self.interfaces != other.interfaces
            || self.annotations != other.annotations
            || self.malformed != other.malformed
            || self.fields.len() != other.fields.len()
            || self.methods.len() != other.methods.len()
        {
            return false;
        }
        for (key, field) in &self.fields {
            let Some(other) = other.fields.get(key) else {
                return false;
            };
            if field.field_type != other.field_type
                || field.access_flags != other.access_flags
                || field.static_value != other.static_value
                || field.annotations != other.annotations
            {
                return false;
            }
        }
        for (key, method) in &self.methods {
            let Some(other) = other.methods.get(key) else {
                return false;
            };
            if method.access_flags != other.access_flags
                || method.annotations != other.annotations
                || method.parameter_annotations != other.parameter_annotations
                || method.body.as_ref().map(|body| &body.hash)
                    != other.body.as_ref().map(|body| &body.hash)
            {
                return false;
            }
        }
        true
    }

    pub fn snapshot(&self, header: &str) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "// semantic class {header}");
        let _ = writeln!(
            out,
            "//   class {} [{}] flags=0x{:x}",
            self.display,
            if self.mapped {
                "mapped"
            } else if self.obfuscated {
                "obfuscated"
            } else {
                "original"
            },
            self.access_flags
        );
        if let Some(enclosing) = &self.enclosing {
            let _ = writeln!(
                out,
                "//   enclosing outer={} method={} ordinal={}",
                enclosing.outer, enclosing.method, enclosing.ordinal
            );
        }
        if self.malformed {
            let _ = writeln!(out, "//   malformed class metadata or code");
        }
        for annotation in &self.annotations {
            let _ = writeln!(out, "//   annotation {annotation}");
        }
        for field in self.fields.values() {
            let _ = writeln!(
                out,
                "//   field {} [{}] flags=0x{:x}{}",
                field.display,
                state_label(field.mapped, field.obfuscated),
                field.access_flags,
                field
                    .static_value
                    .as_ref()
                    .map(|value| format!(" = {value}"))
                    .unwrap_or_default()
            );
            for annotation in &field.annotations {
                let _ = writeln!(out, "//     annotation {annotation}");
            }
        }
        for method in self.methods.values() {
            let _ = writeln!(
                out,
                "//   method {} [{}] flags=0x{:x}{}",
                method.display,
                state_label(method.mapped, method.obfuscated),
                method.access_flags,
                if method.synthetic { " synthetic" } else { "" }
            );
            for annotation in &method.annotations {
                let _ = writeln!(out, "//     annotation {annotation}");
            }
            for (index, annotations) in method.parameter_annotations.iter().enumerate() {
                for annotation in annotations {
                    let _ = writeln!(out, "//     param[{index}] annotation {annotation}");
                }
            }
            if let Some(body) = &method.body {
                for line in body.lines.iter().take(500) {
                    let _ = writeln!(out, "    {line}");
                }
                if body.lines.len() > 500 {
                    let _ = writeln!(
                        out,
                        "    // ... {} more instructions omitted",
                        body.lines.len() - 500
                    );
                }
                let _ = writeln!(
                    out,
                    "    // blocks={} calls={} hash={}",
                    body.blocks.len(),
                    body.calls.iter().cloned().collect::<Vec<_>>().join(","),
                    body.hash
                );
            }
        }
        out
    }
}

fn build_field(
    dex: &DexFile,
    encoded: &droidsaw_dex::decode::EncodedField,
    static_value: Option<&EncodedValue>,
    mapping: Option<&ProguardMapping>,
    annotations: Vec<String>,
) -> Option<FieldSemantics> {
    let field = dex.fields.get(encoded.field_idx.0 as usize)?;
    let class_descriptor = dex.get_type_descriptor(field.class_idx).unwrap_or("L?;");
    let raw_name = dex.get_string(field.name_idx).unwrap_or("?");
    let raw_type = dex.get_type_descriptor(field.type_idx).unwrap_or("?");
    let mapped = mapping
        .map(|mapping| mapping.field_name(class_descriptor, raw_name, raw_type))
        .unwrap_or_else(|| fallback_member(raw_name));
    let field_type = map_descriptor(mapping, raw_type);
    let key = format!("{}:{}", mapped.name, field_type);
    Some(FieldSemantics {
        key,
        display: format!("{} {}", field_type, mapped.name),
        mapped: mapped.mapped,
        obfuscated: mapped.obfuscated,
        field_type,
        access_flags: encoded.access_flags,
        static_value: static_value.map(|value| encoded_value_summary(dex, value, mapping, 0)),
        annotations,
    })
}

#[derive(Default)]
struct MethodAnnotations {
    annotations: Vec<String>,
    parameter_annotations: Vec<Vec<String>>,
}

fn build_method(
    dex: &DexFile,
    bytes: &[u8],
    method_idx: MethodIdx,
    access_flags: u32,
    code_off: u32,
    mapping: Option<&ProguardMapping>,
    annotations: MethodAnnotations,
) -> Option<MethodSemantics> {
    let method = dex.methods.get(method_idx.0 as usize)?;
    let class_descriptor = dex.get_type_descriptor(method.class_idx).ok()?;
    let raw_name = dex.get_string(method.name_idx).ok()?;
    let proto = dex.protos.get(method.proto_idx.0 as usize)?;
    let raw_return = dex.get_type_descriptor(proto.return_type_idx).ok()?;
    let raw_parameters = dex
        .type_lists
        .get(&proto.parameters_off)
        .map(|types| {
            types
                .iter()
                .filter_map(|index| dex.get_type_descriptor(*index).ok())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mapped = mapping
        .map(|mapping| mapping.method_name(class_descriptor, raw_name, &raw_parameters, raw_return))
        .unwrap_or_else(|| fallback_member(raw_name));
    let parameters = raw_parameters
        .iter()
        .map(|parameter| map_descriptor(mapping, parameter))
        .collect::<Vec<_>>();
    let return_type = map_descriptor(mapping, raw_return);
    let signature = format!("({}){}", parameters.join(""), return_type);
    let synthetic = access_flags & SYNTHETIC_FLAG != 0
        || looks_obfuscated_member(raw_name)
        || raw_name.starts_with("lambda$")
        || raw_name.starts_with("access$");
    let raw_reference = method_reference(dex, method_idx, mapping)
        .unwrap_or_else(|| format!("{class_descriptor}->{raw_name}{signature}"));
    let body = if code_off == 0 {
        None
    } else {
        Some(match parse_code_item(bytes, code_off) {
            Ok(code) => normalize_body(&code, dex, mapping),
            Err(_) => malformed_body(),
        })
    };
    let key = if synthetic {
        format!("synthetic:{signature}:{}", mapped.name)
    } else {
        format!("{}{}", mapped.name, signature)
    };
    Some(MethodSemantics {
        key,
        display: format!("{}{}", mapped.name, signature),
        mapped: mapped.mapped,
        obfuscated: mapped.obfuscated,
        synthetic,
        access_flags,
        signature,
        raw_reference,
        annotations: annotations.annotations,
        parameter_annotations: annotations.parameter_annotations,
        body,
    })
}

fn malformed_body() -> MethodBody {
    let line = "malformed-code-item".to_string();
    let mut hasher = Sha256::new();
    hasher.update(line.as_bytes());
    hasher.update(b"\n");
    MethodBody {
        lines: vec![line],
        calls: BTreeSet::new(),
        blocks: Vec::new(),
        hash: hex_digest(&hasher.finalize()),
        lambdas: Vec::new(),
    }
}

fn normalize_body(
    code: &droidsaw_dex::decode::CodeItem,
    dex: &DexFile,
    mapping: Option<&ProguardMapping>,
) -> MethodBody {
    let address_index: BTreeMap<u32, usize> = code
        .instructions
        .iter()
        .enumerate()
        .map(|(index, instruction)| (instruction.addr, index))
        .collect();
    let payload_index: BTreeMap<u32, usize> = code
        .payloads
        .keys()
        .enumerate()
        .map(|(index, address)| (*address, index))
        .collect();
    let mut registers: BTreeMap<u16, String> = BTreeMap::new();
    let mut lines = Vec::new();
    let mut calls = BTreeSet::new();
    let mut lambdas = Vec::new();

    for instruction in &code.instructions {
        let mut register = |value: u16| {
            if let Some(name) = registers.get(&value) {
                return name.clone();
            }
            let name = format!("v{}", registers.len());
            registers.insert(value, name.clone());
            name
        };
        let mut parts = vec![format!("{:?}", instruction.op)];
        if let Some(destination) = instruction.dst {
            parts.push(format!("d={}", register(destination)));
        }
        for source in instruction.src.as_slice() {
            parts.push(format!("s={}", register(*source)));
        }
        if instruction.literal != 0 {
            parts.push(format!("lit={}", instruction.literal));
        }
        if let Some(target) = instruction.target {
            let target = if matches!(
                instruction.op,
                Opcode::PackedSwitch | Opcode::SparseSwitch | Opcode::FillArrayData
            ) {
                payload_index
                    .get(&target)
                    .map(|index| format!("p{index}"))
                    .unwrap_or_else(|| format!("payload@{target}"))
            } else {
                target_index(target, &address_index)
            };
            parts.push(format!("target={target}"));
        }
        if let Some(pool) = instruction.pool_idx {
            let reference = pool_reference(dex, pool, mapping, &mut calls, &mut lambdas);
            if !reference.is_empty() {
                parts.push(reference);
            }
        }
        lines.push(parts.join(" "));
    }

    for (ordinal, (_, payload)) in code.payloads.iter().enumerate() {
        lines.push(format!(
            "payload:p{ordinal}={}",
            payload_summary(payload, &address_index)
        ));
    }
    let handler_summaries: Vec<String> = code
        .catch_handlers
        .iter()
        .map(|handler| handler_summary(dex, handler, mapping, &address_index))
        .collect();
    let mut handler_lines: Vec<String> = handler_summaries
        .iter()
        .map(|summary| format!("handler={summary}"))
        .collect();
    handler_lines.sort();
    lines.extend(handler_lines);
    let mut try_lines = Vec::new();
    for try_item in &code.tries {
        let end = try_item
            .start_addr
            .saturating_add(u32::from(try_item.insn_count));
        let handler = handler_summaries
            .get(try_item.handler_idx)
            .cloned()
            .unwrap_or_else(|| format!("handler#{}", try_item.handler_idx));
        try_lines.push(format!(
            "try=start={} end={} handler={handler}",
            target_index(try_item.start_addr, &address_index),
            boundary_index(end, &address_index)
        ));
    }
    try_lines.sort();
    lines.extend(try_lines);

    let blocks = instruction_blocks(&lines);
    let mut hasher = Sha256::new();
    for line in &lines {
        hasher.update(line.as_bytes());
        hasher.update(b"\n");
    }
    MethodBody {
        lines,
        calls,
        blocks,
        hash: hex_digest(&hasher.finalize()),
        lambdas,
    }
}

fn payload_summary(
    payload: &droidsaw_dex::decode::PayloadData,
    address_index: &BTreeMap<u32, usize>,
) -> String {
    match payload {
        droidsaw_dex::decode::PayloadData::PackedSwitch { first_key, targets } => format!(
            "PackedSwitch first_key={first_key} targets={}",
            targets
                .iter()
                .map(|target| target_index(*target, address_index))
                .collect::<Vec<_>>()
                .join(",")
        ),
        droidsaw_dex::decode::PayloadData::SparseSwitch { keys, targets } => format!(
            "SparseSwitch keys={} targets={}",
            keys.iter()
                .map(|key| key.to_string())
                .collect::<Vec<_>>()
                .join(","),
            targets
                .iter()
                .map(|target| target_index(*target, address_index))
                .collect::<Vec<_>>()
                .join(",")
        ),
        droidsaw_dex::decode::PayloadData::FillArrayData {
            element_width,
            data,
        } => format!(
            "FillArrayData width={element_width} bytes={} hash={}",
            data.len(),
            hex_digest(&Sha256::digest(data))
        ),
    }
}

fn handler_summary(
    dex: &DexFile,
    handler: &droidsaw_dex::decode::CatchHandler,
    mapping: Option<&ProguardMapping>,
    address_index: &BTreeMap<u32, usize>,
) -> String {
    let catches = handler
        .catches
        .iter()
        .map(|catch| {
            format!(
                "{}:{}",
                map_type(dex, catch.exception_type, mapping),
                target_index(catch.handler_addr, address_index)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let catch_all = handler
        .catch_all_addr
        .map(|address| target_index(address, address_index))
        .unwrap_or_else(|| "-".to_string());
    format!("catches=[{catches}] catch_all={catch_all}")
}

fn target_index(address: u32, address_index: &BTreeMap<u32, usize>) -> String {
    address_index
        .get(&address)
        .map(|index| format!("i{index}"))
        .unwrap_or_else(|| format!("a{address}"))
}

/// End addresses (notably try-region ends) are instruction boundaries rather
/// than instruction starts, so map them to the number of preceding
/// instructions. This stays stable when instruction encodings change width.
fn boundary_index(address: u32, address_index: &BTreeMap<u32, usize>) -> String {
    if let Some(index) = address_index.get(&address) {
        return format!("i{index}");
    }
    format!("i{}", address_index.range(..address).count())
}

fn pool_reference(
    dex: &DexFile,
    pool: PoolIndex,
    mapping: Option<&ProguardMapping>,
    calls: &mut BTreeSet<String>,
    lambdas: &mut Vec<LambdaSite>,
) -> String {
    match pool {
        PoolIndex::String(index) => format!("str={:?}", dex.get_string(index).unwrap_or("?")),
        PoolIndex::Type(index) => format!("type={}", map_type(dex, index, mapping)),
        PoolIndex::Field(index) => field_reference(dex, index, mapping)
            .map(|reference| {
                calls.insert(reference.clone());
                format!("field={reference}")
            })
            .unwrap_or_default(),
        PoolIndex::Method(index) => method_reference(dex, index, mapping)
            .map(|reference| {
                calls.insert(reference.clone());
                format!("method={reference}")
            })
            .unwrap_or_default(),
        PoolIndex::MethodAndProto(index, proto) => method_reference(dex, index, mapping)
            .map(|reference| {
                calls.insert(reference.clone());
                format!(
                    "method={reference}:proto={}",
                    proto_reference(dex, proto, mapping)
                )
            })
            .unwrap_or_default(),
        PoolIndex::CallSite(index) => match call_site_reference(dex, index, mapping) {
            Some((reference, implementation, bootstrap)) => {
                calls.insert(reference.clone());
                if let Some(implementation) = implementation {
                    lambdas.push(LambdaSite {
                        implementation,
                        bootstrap,
                    });
                }
                format!("call-site={reference}")
            }
            None => "call-site=<malformed>".to_string(),
        },
    }
}

fn call_site_reference(
    dex: &DexFile,
    index: droidsaw_dex::ids::CallSiteIdx,
    mapping: Option<&ProguardMapping>,
) -> Option<(String, Option<String>, String)> {
    let offset = *dex.call_site_ids.get(index.0 as usize)?;
    let values = dex.encoded_arrays.get(&offset)?;
    let first = values.first()?;
    let bootstrap = match first {
        EncodedValue::MethodHandle(handle) => method_handle_reference(dex, *handle, mapping)
            .unwrap_or_else(|| format!("handle#{}", handle.0)),
        other => encoded_value_summary(dex, other, mapping, 0),
    };
    let sam = match values.get(1) {
        Some(EncodedValue::String(string)) => dex.get_string(*string).unwrap_or("?").to_string(),
        Some(other) => encoded_value_summary(dex, other, mapping, 0),
        None => "?".to_string(),
    };
    let args = values
        .iter()
        .skip(2)
        .map(|value| encoded_value_summary(dex, value, mapping, 0))
        .collect::<Vec<_>>();
    // LambdaMetafactory call sites carry the implementation handle as the
    // only MethodHandle bootstrap argument. Different toolchains place it at
    // different argument slots, so locate it by type instead of a fixed index.
    let implementation = values.iter().skip(2).find_map(|value| match value {
        EncodedValue::MethodHandle(handle) => method_handle_reference(dex, *handle, mapping),
        _ => None,
    });
    let implementation_label = implementation.as_deref().unwrap_or("none");
    Some((
        format!(
            "bootstrap={bootstrap} sam={sam} impl={implementation_label} args=[{}]",
            args.join(",")
        ),
        implementation,
        bootstrap,
    ))
}

fn method_handle_reference(
    dex: &DexFile,
    handle: droidsaw_dex::ids::MethodHandleIdx,
    mapping: Option<&ProguardMapping>,
) -> Option<String> {
    let handle = dex.method_handles.get(handle.0 as usize)?;
    match handle.kind {
        0..=3 => field_reference(dex, FieldIdx(u32::from(handle.field_or_method_id)), mapping),
        4..=8 => method_reference(
            dex,
            MethodIdx(u32::from(handle.field_or_method_id)),
            mapping,
        ),
        _ => None,
    }
}

fn method_reference(
    dex: &DexFile,
    index: MethodIdx,
    mapping: Option<&ProguardMapping>,
) -> Option<String> {
    let method = dex.methods.get(index.0 as usize)?;
    let class_descriptor = dex.get_type_descriptor(method.class_idx).ok()?;
    let name = dex.get_string(method.name_idx).ok()?;
    let proto = dex.protos.get(method.proto_idx.0 as usize)?;
    let return_type = dex.get_type_descriptor(proto.return_type_idx).ok()?;
    let parameters = dex
        .type_lists
        .get(&proto.parameters_off)
        .map(|types| {
            types
                .iter()
                .filter_map(|index| dex.get_type_descriptor(*index).ok())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mapped = mapping
        .map(|mapping| mapping.method_name(class_descriptor, name, &parameters, return_type))
        .unwrap_or_else(|| fallback_member(name));
    Some(format!(
        "{}->{}{}",
        map_descriptor(mapping, class_descriptor),
        mapped.name,
        proto_reference(dex, method.proto_idx, mapping)
    ))
}

fn field_reference(
    dex: &DexFile,
    index: FieldIdx,
    mapping: Option<&ProguardMapping>,
) -> Option<String> {
    let field = dex.fields.get(index.0 as usize)?;
    let class_descriptor = dex.get_type_descriptor(field.class_idx).ok()?;
    let name = dex.get_string(field.name_idx).ok()?;
    let field_type = dex.get_type_descriptor(field.type_idx).ok()?;
    let mapped = mapping
        .map(|mapping| mapping.field_name(class_descriptor, name, field_type))
        .unwrap_or_else(|| fallback_member(name));
    Some(format!(
        "{}->{}:{}",
        map_descriptor(mapping, class_descriptor),
        mapped.name,
        map_descriptor(mapping, field_type)
    ))
}

fn encoded_value_summary(
    dex: &DexFile,
    value: &EncodedValue,
    mapping: Option<&ProguardMapping>,
    depth: usize,
) -> String {
    if depth > 16 {
        return "...".to_string();
    }
    match value {
        EncodedValue::Byte(value) => value.to_string(),
        EncodedValue::Short(value) => value.to_string(),
        EncodedValue::Char(value) => format!("'\\u{{{value:x}}}'"),
        EncodedValue::Int(value) => value.to_string(),
        EncodedValue::Long(value) => value.to_string(),
        EncodedValue::Float(value) => format!("{value:?}"),
        EncodedValue::Double(value) => format!("{value:?}"),
        EncodedValue::String(index) => {
            format!("{:?}", dex.get_string(*index).unwrap_or("?"))
        }
        EncodedValue::Type(index) => map_type(dex, *index, mapping),
        EncodedValue::Field(index) | EncodedValue::Enum(index) => {
            field_reference(dex, *index, mapping).unwrap_or_else(|| format!("field#{}", index.0))
        }
        EncodedValue::Method(index) => {
            method_reference(dex, *index, mapping).unwrap_or_else(|| format!("method#{}", index.0))
        }
        EncodedValue::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(|value| encoded_value_summary(dex, value, mapping, depth + 1))
                .collect::<Vec<_>>()
                .join(",")
        ),
        EncodedValue::Annotation(annotation) => {
            encoded_annotation_summary(dex, annotation, mapping, depth + 1)
        }
        EncodedValue::Null => "null".to_string(),
        EncodedValue::Boolean(value) => value.to_string(),
        EncodedValue::MethodType(index) => proto_reference(dex, *index, mapping),
        EncodedValue::MethodHandle(index) => method_handle_reference(dex, *index, mapping)
            .unwrap_or_else(|| format!("handle#{}", index.0)),
    }
}

fn encoded_annotation_summary(
    dex: &DexFile,
    annotation: &EncodedAnnotation,
    mapping: Option<&ProguardMapping>,
    depth: usize,
) -> String {
    let type_name = map_type(dex, annotation.type_idx, mapping);
    let mut elements: Vec<(String, String)> = annotation
        .elements
        .iter()
        .map(|(name, value)| {
            (
                dex.get_string(*name).unwrap_or("?").to_string(),
                encoded_value_summary(dex, value, mapping, depth + 1),
            )
        })
        .collect();
    elements.sort();
    let elements = elements
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join(",");
    format!("@{type_name}({elements})")
}

fn annotation_summary(
    dex: &DexFile,
    item: &AnnotationItem,
    mapping: Option<&ProguardMapping>,
) -> String {
    let visibility = match item.visibility {
        0 => "build".to_string(),
        1 => "runtime".to_string(),
        2 => "system".to_string(),
        other => format!("visibility{other}"),
    };
    format!(
        "{visibility} {}",
        encoded_annotation_summary(dex, &item.annotation, mapping, 0)
    )
}

fn annotation_set_summaries(
    dex: &DexFile,
    set_off: u32,
    mapping: Option<&ProguardMapping>,
) -> Vec<String> {
    if set_off == 0 {
        return Vec::new();
    }
    let Some(entries) = dex.annotation_sets.get(&set_off) else {
        return vec!["<missing-annotation-set>".to_string()];
    };
    let mut summaries = entries
        .iter()
        .map(|offset| {
            dex.annotation_items
                .get(offset)
                .map(|item| annotation_summary(dex, item, mapping))
                .unwrap_or_else(|| "<missing-annotation-item>".to_string())
        })
        .collect::<Vec<_>>();
    summaries.sort();
    summaries
}

fn proto_reference(dex: &DexFile, proto: ProtoIdx, mapping: Option<&ProguardMapping>) -> String {
    let Some(proto) = dex.protos.get(proto.0 as usize) else {
        return "()?".to_string();
    };
    let parameters = dex
        .type_lists
        .get(&proto.parameters_off)
        .map(|types| {
            types
                .iter()
                .filter_map(|index| dex.get_type_descriptor(*index).ok())
                .map(|descriptor| map_descriptor(mapping, descriptor))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    format!(
        "({}){}",
        parameters.join(""),
        map_type(dex, proto.return_type_idx, mapping)
    )
}

fn map_type(dex: &DexFile, index: TypeIdx, mapping: Option<&ProguardMapping>) -> String {
    dex.get_type_descriptor(index)
        .map(|descriptor| map_descriptor(mapping, descriptor))
        .unwrap_or_else(|_| "?".to_string())
}

fn map_descriptor(mapping: Option<&ProguardMapping>, descriptor: &str) -> String {
    mapping
        .map(|mapping| mapping.map_descriptor(descriptor))
        .unwrap_or_else(|| descriptor.to_string())
}

fn fallback_member(name: &str) -> MappedName {
    MappedName {
        name: name.to_string(),
        mapped: false,
        obfuscated: looks_obfuscated_member(name),
    }
}

fn state_label(mapped: bool, obfuscated: bool) -> &'static str {
    if mapped {
        "mapped"
    } else if obfuscated {
        "obfuscated"
    } else {
        "original"
    }
}

/// Stable key for a synthetic lambda/anon class method. Deliberately excludes
/// `$1`, `lambda$...$0` and other compiler-generated member names: the outer
/// class identity, enclosing method signature, invokedynamic bootstrap and
/// per-method ordinal are enough to recognize the same implementation.
pub(crate) fn lambda_key(outer: &str, method: &str, ordinal: usize, bootstrap: &str) -> String {
    format!("lambda:{outer}:{method}:{ordinal}:{bootstrap}")
}

fn is_resource_name(name: &str) -> bool {
    let trimmed = name
        .trim_start_matches('L')
        .trim_end_matches(';')
        .trim_end_matches('/');
    let simple = trimmed.rsplit('/').next().unwrap_or(trimmed);
    simple == "R" || simple.starts_with("R$")
}

pub(crate) fn is_generated_class_name(name: &str) -> bool {
    let trimmed = name.trim_start_matches('L').trim_end_matches(';');
    trimmed.contains("$$ExternalSynthetic")
        || trimmed.contains("$$Lambda$")
        || trimmed.contains("$$ExternalSyntheticLambda")
        || trimmed.ends_with("$-CC")
        || trimmed.contains("/$$")
}

fn structure_key(
    access_flags: u32,
    superclass: &Option<String>,
    interfaces: &[String],
    fields: &BTreeMap<String, FieldSemantics>,
    methods: &BTreeMap<String, MethodSemantics>,
    malformed: bool,
) -> String {
    let mut field_types: Vec<String> = fields
        .values()
        .map(|field| format!("{}:{}", field.field_type, field.access_flags))
        .collect();
    field_types.sort();
    let mut method_types: Vec<String> = methods
        .values()
        .map(|method| {
            format!(
                "{}:{}:{}",
                method.signature, method.access_flags, method.synthetic
            )
        })
        .collect();
    method_types.sort();
    let mut interfaces = interfaces.to_vec();
    interfaces.sort();
    format!(
        "flags={access_flags:#x};malformed={malformed};super={superclass:?};interfaces={interfaces:?};fields={field_types:?};methods={method_types:?}"
    )
}

fn instruction_blocks(lines: &[String]) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current = String::new();
    for line in lines {
        current.push_str(line);
        current.push('\n');
        let opcode = line.split_whitespace().next().unwrap_or_default();
        if opcode.starts_with("Goto")
            || opcode.starts_with("If")
            || opcode.starts_with("PackedSwitch")
            || opcode.starts_with("SparseSwitch")
            || opcode.starts_with("Return")
            || opcode == "Throw"
        {
            blocks.push(hex_digest(&Sha256::digest(current.as_bytes())));
            current.clear();
        }
    }
    if !current.is_empty() {
        blocks.push(hex_digest(&Sha256::digest(current.as_bytes())));
    }
    blocks
}

fn hex_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
#[path = "../../tests/unit/diff/dex_semantic.rs"]
mod tests;
