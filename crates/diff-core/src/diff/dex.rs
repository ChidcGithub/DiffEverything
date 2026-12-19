use crate::diff::dex_semantic::DexSemanticModel;
use crate::diff::mapping::ProguardMapping;
use crate::diff::text;
use crate::model::TextDiff;
use droidsaw_dex::DexFile;
use droidsaw_dex::classes::{TypeToClassDefMap, decompile_class_ext_with_census};
use droidsaw_dex::ids::ClassDefItem;
use droidsaw_dex::r8_inversion::{TrampolineCensus, build_trampoline_census};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Per-DEX decompiler state shared by parallel class decompilation.
///
/// `droidsaw_dex::classes::decompile_class` rebuilds its trampoline census and
/// scans `class_defs` for each class. Building the census and type-to-class
/// map once per DEX avoids that quadratic cost on large APKs while producing
/// the same Java source.
struct DecompileContext {
    type_to_class_def: TypeToClassDefMap,
    census: TrampolineCensus,
}

impl DecompileContext {
    fn new(dex: &DexFile) -> Self {
        Self {
            type_to_class_def: TypeToClassDefMap::build(dex),
            census: build_trampoline_census(dex),
        }
    }

    fn decompile(
        &self,
        dex: &DexFile,
        bytes: &[u8],
        class_def: &ClassDefItem,
        descriptor: &str,
    ) -> String {
        catch_unwind(AssertUnwindSafe(|| {
            decompile_class_ext_with_census(
                dex,
                bytes,
                class_def,
                None,
                Some(&self.type_to_class_def),
                Some(&self.census),
            )
        }))
        .unwrap_or_else(|_| format!("// decompilation panicked for {descriptor}\n"))
    }
}

/// Decompile every class in a DEX file to Java source using droidsaw-dex.
///
/// Classes are decompiled in parallel because large multidex APKs contain
/// thousands of independent classes. A panic in one class is isolated and
/// recorded as a comment.
pub fn decompile_dex_classes(bytes: &[u8]) -> Result<BTreeMap<String, String>, String> {
    let dex = DexFile::parse(bytes, None).map_err(|error| format!("DEX parse: {error:?}"))?;
    let context = DecompileContext::new(&dex);
    let classes: Vec<(String, String)> = dex
        .class_defs
        .par_iter()
        .enumerate()
        .filter(|(index, _)| !dex.class_def_is_shadowed(*index))
        .map(|(_, class_def)| {
            let descriptor = dex
                .get_type_descriptor(class_def.class_idx)
                .unwrap_or("L?;")
                .to_string();
            let source = context.decompile(&dex, bytes, class_def, &descriptor);
            (descriptor, source)
        })
        .collect();
    let mut classes_by_descriptor = BTreeMap::new();
    for (descriptor, source) in classes {
        classes_by_descriptor.insert(descriptor, source);
    }
    if classes_by_descriptor.is_empty() {
        return Err("DEX contains no classes".to_string());
    }
    Ok(classes_by_descriptor)
}

/// Decompile a DEX file into one Java source listing sorted by descriptor.
///
/// This keeps the historical single-string API for tests and callers that
/// need the full source. Comparison uses [`compare_dex`] instead so unchanged
/// classes can be collapsed before the line diff.
pub fn decompile_dex(bytes: &[u8]) -> Result<String, String> {
    let classes = decompile_dex_classes(bytes)?;
    let mut output = String::new();
    for (descriptor, source) in classes {
        output.push_str("// class ");
        output.push_str(&descriptor);
        output.push('\n');
        output.push_str(&source);
        if !source.ends_with('\n') {
            output.push('\n');
        }
        output.push('\n');
    }
    Ok(output)
}

/// Compare two DEX files at class granularity.
///
/// Decompiling every class and then running a line diff over both full
/// listings is extremely expensive for multidex APKs: the decompiled text can
/// exceed 60 MB and contain millions of lines. Classes with identical
/// decompiled source are therefore omitted before the line diff, and only
/// changed, added or removed classes are rendered. The resulting report still
/// contains every actual code change, with a summary of how many classes were
/// unchanged.
const FULL_SOURCE_CLASS_LIMIT: usize = 64;
const MAX_LISTED_CLASSES: usize = 200;
const MAX_CHANGED_CLASSES: usize = 100;

/// Compare two DEX files at class granularity.
///
/// Decompiling every class and running a line diff over both full listings is
/// extremely expensive for multidex APKs: the decompiled text can exceed 60 MB
/// and millions of lines. This comparison first parses both DEX files, then:
///
/// - decompiles only classes present on both sides, so changed classes can be
///   compared as Java source;
/// - lists descriptors for large one-sided class sets instead of decompiling
///   thousands of added/removed classes;
/// - caps the number of changed classes included in the text report.
///
/// Every actual class-level change is still summarized. For small APKs, full
/// source is kept for one-sided classes as before.
pub fn compare_dex(
    left_bytes: &[u8],
    right_bytes: &[u8],
    context: usize,
    max_hunks: usize,
    mapping: Option<&ProguardMapping>,
) -> Result<TextDiff, String> {
    let left_dex =
        DexFile::parse(left_bytes, None).map_err(|error| format!("DEX parse (left): {error:?}"))?;
    let right_dex = DexFile::parse(right_bytes, None)
        .map_err(|error| format!("DEX parse (right): {error:?}"))?;
    let left_model = DexSemanticModel::build_from_dex(&left_dex, left_bytes, mapping)?;
    let right_model = DexSemanticModel::build_from_dex(&right_dex, right_bytes, mapping)?;
    let left_classes = class_indices(&left_dex, mapping, &left_model);
    let right_classes = class_indices(&right_dex, mapping, &right_model);

    let mut pairs: Vec<DexClassPair> = left_classes
        .iter()
        .filter_map(|(key, left)| {
            right_classes.get(key).map(|right| DexClassPair {
                left_key: key.clone(),
                right_key: key.clone(),
                left_index: left.index,
                right_index: right.index,
                left_descriptor: left.descriptor.clone(),
                right_descriptor: right.descriptor.clone(),
            })
        })
        .collect();
    let mut paired_left: BTreeSet<String> =
        pairs.iter().map(|pair| pair.left_key.clone()).collect();
    let mut paired_right: BTreeSet<String> =
        pairs.iter().map(|pair| pair.right_key.clone()).collect();

    // When a mapping is unavailable, a class rename changes the descriptor and
    // used to become an add+remove pair. Match remaining classes by stable
    // member/method structure instead.
    for (left_key, right_key) in left_model.structural_matches(&right_model) {
        if paired_left.contains(&left_key) || paired_right.contains(&right_key) {
            continue;
        }
        let (Some(left), Some(right)) =
            (left_classes.get(&left_key), right_classes.get(&right_key))
        else {
            continue;
        };
        pairs.push(DexClassPair {
            left_key: left_key.clone(),
            right_key: right_key.clone(),
            left_index: left.index,
            right_index: right.index,
            left_descriptor: left.descriptor.clone(),
            right_descriptor: right.descriptor.clone(),
        });
        paired_left.insert(left_key);
        paired_right.insert(right_key);
    }
    pairs.sort_by(|left, right| left.left_key.cmp(&right.left_key));

    let only_left: Vec<String> = left_classes
        .keys()
        .filter(|key| !paired_left.contains(*key))
        .cloned()
        .collect();
    let only_right: Vec<String> = right_classes
        .keys()
        .filter(|key| !paired_right.contains(*key))
        .cloned()
        .collect();
    let changed: Vec<DexClassPair> = pairs
        .iter()
        .filter(|pair| {
            let left = left_model.classes.get(&pair.left_key);
            let right = right_model.classes.get(&pair.right_key);
            match (left, right) {
                (Some(left), Some(right)) => !left.equivalent(right),
                _ => true,
            }
        })
        .cloned()
        .collect();

    let left_full_source = only_left.len() <= FULL_SOURCE_CLASS_LIMIT;
    let right_full_source = only_right.len() <= FULL_SOURCE_CLASS_LIMIT;
    let rendered_changed = &changed[..changed.len().min(MAX_CHANGED_CLASSES)];

    let mut left_jobs: Vec<usize> = rendered_changed
        .iter()
        .map(|pair| pair.left_index)
        .collect();
    let mut right_jobs: Vec<usize> = rendered_changed
        .iter()
        .map(|pair| pair.right_index)
        .collect();
    if left_full_source {
        left_jobs.extend(
            only_left
                .iter()
                .filter_map(|key| left_classes.get(key).map(|class| class.index)),
        );
    }
    if right_full_source {
        right_jobs.extend(
            only_right
                .iter()
                .filter_map(|key| right_classes.get(key).map(|class| class.index)),
        );
    }

    let left_sources = decompile_indices(&left_dex, left_bytes, &left_jobs);
    let right_sources = decompile_indices(&right_dex, right_bytes, &right_jobs);
    let total = left_classes.len() + only_right.len();
    let mut summary = format!(
        "// DEX class summary: total={} common={} changed={} only-left={} only-right={}\n\
         // unchanged classes are omitted from this report\n",
        total,
        pairs.len(),
        changed.len(),
        only_left.len(),
        only_right.len()
    );
    if !left_full_source || !right_full_source {
        summary.push_str(
            "// large one-sided class sets are listed by descriptor; class bodies are omitted\n",
        );
    }
    let mut left_view = summary.clone();
    let mut right_view = summary;

    if !only_left.is_empty() {
        let header = format!("// classes only in left: {}\n", only_left.len());
        left_view.push_str(&header);
        right_view.push_str(&header);
        if left_full_source {
            for key in &only_left {
                if let Some(class) = left_classes.get(key)
                    && let Some(source) = left_sources.get(&class.descriptor)
                {
                    push_class(
                        &mut left_view,
                        &class_header(&class.descriptor, mapping),
                        source,
                    );
                }
            }
        } else {
            for key in only_left.iter().take(MAX_LISTED_CLASSES) {
                if let Some(class) = left_classes.get(key) {
                    left_view.push_str("// ");
                    left_view.push_str(&class_label(&class.descriptor, mapping));
                    left_view.push('\n');
                }
            }
            if only_left.len() > MAX_LISTED_CLASSES {
                let note = format!(
                    "// ... {} more only-left classes\n",
                    only_left.len() - MAX_LISTED_CLASSES
                );
                left_view.push_str(&note);
                right_view.push_str(&note);
            }
        }
    }

    if !only_right.is_empty() {
        let header = format!("// classes only in right: {}\n", only_right.len());
        left_view.push_str(&header);
        right_view.push_str(&header);
        if right_full_source {
            for key in &only_right {
                if let Some(class) = right_classes.get(key)
                    && let Some(source) = right_sources.get(&class.descriptor)
                {
                    push_class(
                        &mut right_view,
                        &class_header(&class.descriptor, mapping),
                        source,
                    );
                }
            }
        } else {
            for key in only_right.iter().take(MAX_LISTED_CLASSES) {
                if let Some(class) = right_classes.get(key) {
                    right_view.push_str("// ");
                    right_view.push_str(&class_label(&class.descriptor, mapping));
                    right_view.push('\n');
                }
            }
            if only_right.len() > MAX_LISTED_CLASSES {
                let note = format!(
                    "// ... {} more only-right classes\n",
                    only_right.len() - MAX_LISTED_CLASSES
                );
                left_view.push_str(&note);
                right_view.push_str(&note);
            }
        }
    }

    if !changed.is_empty() {
        let header = format!("// changed classes: {}\n", changed.len());
        left_view.push_str(&header);
        right_view.push_str(&header);
        for pair in rendered_changed {
            if let Some(source) = left_sources.get(&pair.left_descriptor) {
                push_class(
                    &mut left_view,
                    &class_header(&pair.left_descriptor, mapping),
                    source,
                );
            }
            if let Some(source) = right_sources.get(&pair.right_descriptor) {
                push_class(
                    &mut right_view,
                    &class_header(&pair.right_descriptor, mapping),
                    source,
                );
            }
        }
        if changed.len() > MAX_CHANGED_CLASSES {
            let note = format!(
                "// ... {} more changed classes omitted\n",
                changed.len() - MAX_CHANGED_CLASSES
            );
            left_view.push_str(&note);
            right_view.push_str(&note);
        }

        // Method-level semantic snapshot. The Java source above is optimized
        // for humans; this view normalizes register numbers, branch targets and
        // constant-pool references, then compares opcode sequences.
        let semantic_header = "// --- method-level semantic comparison (normalized registers/branches/pool refs) ---\n";
        left_view.push_str(semantic_header);
        right_view.push_str(semantic_header);
        for pair in rendered_changed {
            let (Some(left), Some(right)) = (
                left_model.classes.get(&pair.left_key),
                right_model.classes.get(&pair.right_key),
            ) else {
                continue;
            };
            let label = if pair.left_key == pair.right_key {
                class_label(&pair.left_descriptor, mapping)
            } else {
                format!(
                    "{} <-> {} (structurally matched)",
                    class_label(&pair.left_descriptor, mapping),
                    class_label(&pair.right_descriptor, mapping)
                )
            };
            left_view.push_str(&left.snapshot(&label));
            right_view.push_str(&right.snapshot(&label));
        }
    }

    let mut diff =
        text::compare_text_options(&left_view, &right_view, context, max_hunks, false, false);
    diff.format = "dex-java".to_string();
    diff.encoding_left = "utf-8".to_string();
    diff.encoding_right = "utf-8".to_string();
    Ok(diff)
}

#[derive(Debug, Clone)]
struct DexClassRef {
    index: usize,
    descriptor: String,
}

#[derive(Debug, Clone)]
struct DexClassPair {
    left_key: String,
    right_key: String,
    left_index: usize,
    right_index: usize,
    left_descriptor: String,
    right_descriptor: String,
}

fn class_name(
    descriptor: &str,
    mapping: Option<&ProguardMapping>,
) -> crate::diff::mapping::MappedName {
    mapping
        .map(|mapping| mapping.class_name(descriptor))
        .unwrap_or_else(|| crate::diff::mapping::MappedName::unmapped(descriptor))
}

fn class_header(descriptor: &str, mapping: Option<&ProguardMapping>) -> String {
    let name = class_name(descriptor, mapping);
    if name.mapped {
        format!("// class {descriptor} -> {}\n", name.name)
    } else if name.obfuscated {
        format!("// class {} [obfuscated]\n", name.name)
    } else {
        format!("// class {descriptor}\n")
    }
}

fn class_label(descriptor: &str, mapping: Option<&ProguardMapping>) -> String {
    let name = class_name(descriptor, mapping);
    if name.mapped {
        name.name
    } else if name.obfuscated {
        format!("{} [obfuscated]", name.name)
    } else {
        descriptor.to_string()
    }
}

fn class_indices(
    dex: &DexFile,
    mapping: Option<&ProguardMapping>,
    model: &DexSemanticModel,
) -> BTreeMap<String, DexClassRef> {
    let mut classes = BTreeMap::new();
    for (index, class_def) in dex.class_defs.iter().enumerate() {
        // Match AOSP first-wins resolution for duplicate class_idx rows.
        if dex.class_def_is_shadowed(index) {
            continue;
        }
        let Ok(descriptor) = dex.get_type_descriptor(class_def.class_idx) else {
            continue;
        };
        let base_key = model
            .keys_by_descriptor
            .get(descriptor)
            .cloned()
            .unwrap_or_else(|| {
                mapping
                    .map(|mapping| mapping.class_name(descriptor).name)
                    .unwrap_or_else(|| descriptor.to_string())
            });
        let mut key = base_key.clone();
        if classes.contains_key(&key) {
            key = format!("{base_key}#{descriptor}");
            let mut suffix = 2usize;
            while classes.contains_key(&key) {
                key = format!("{base_key}#{descriptor}#{suffix}");
                suffix = suffix.saturating_add(1);
            }
        }
        classes.insert(
            key,
            DexClassRef {
                index,
                descriptor: descriptor.to_string(),
            },
        );
    }
    classes
}

fn decompile_indices(dex: &DexFile, bytes: &[u8], indices: &[usize]) -> BTreeMap<String, String> {
    if indices.is_empty() {
        return BTreeMap::new();
    }
    let context = DecompileContext::new(dex);
    let classes: Vec<(String, String)> = indices
        .par_iter()
        .filter_map(|index| {
            let class_def = dex.class_defs.get(*index)?;
            let descriptor = dex
                .get_type_descriptor(class_def.class_idx)
                .unwrap_or("L?;")
                .to_string();
            let source = context.decompile(dex, bytes, class_def, &descriptor);
            Some((descriptor, source))
        })
        .collect();
    // Indexed parallel collection preserves input order, so duplicate
    // descriptors resolve deterministically rather than by rayon's reduction
    // order.
    let mut sources = BTreeMap::new();
    for (descriptor, source) in classes {
        sources.insert(descriptor, source);
    }
    sources
}

fn push_class(output: &mut String, header: &str, source: &str) {
    output.push_str(header);
    output.push_str(source);
    if !source.is_empty() && !source.ends_with('\n') {
        output.push('\n');
    }
    output.push('\n');
}

#[cfg(test)]
#[path = "../../tests/unit/diff/dex.rs"]
mod tests;
