use crate::diff::dex_semantic::{ClassSemantics, DexSemanticModel};
use crate::diff::mapping::ProguardMapping;
use crate::diff::text;
use crate::model::TextDiff;
use crate::panic_guard::catch_silent;
use droidsaw_dex::DexFile;
use droidsaw_dex::classes::{TypeToClassDefMap, decompile_class_ext_with_census};
use droidsaw_dex::ids::ClassDefItem;
use droidsaw_dex::r8_inversion::{TrampolineCensus, build_trampoline_census};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::collections::BTreeSet;

/// How generated DEX classes (`R$*` resource holders, synthetic classes and
/// synthetic lambda/trampoline classes) are handled in the class report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DexGeneratedClasses {
    /// Default: keep comparing them (so a generated-only change still reports
    /// DIFFERENT) but collapse their source/semantic detail into a short note.
    #[default]
    Fold,
    /// Render generated classes exactly like ordinary classes.
    Include,
    /// Exclude generated classes from the comparison entirely.
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DexCompareOptions {
    pub generated: DexGeneratedClasses,
}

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
        catch_silent(|| {
            decompile_class_ext_with_census(
                dex,
                bytes,
                class_def,
                None,
                Some(&self.type_to_class_def),
                Some(&self.census),
            )
        })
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
    let decompile = |class_def: &ClassDefItem| {
        let descriptor = dex
            .get_type_descriptor(class_def.class_idx)
            .unwrap_or("L?;")
            .to_string();
        let source = context.decompile(&dex, bytes, class_def, &descriptor);
        (descriptor, source)
    };
    let classes: Vec<(String, String)> = if crate::parallel::enabled() {
        crate::parallel::run(|| {
            dex.class_defs
                .par_iter()
                .enumerate()
                .filter(|(index, _)| !dex.class_def_is_shadowed(*index))
                .map(|(_, class_def)| decompile(class_def))
                .collect()
        })
    } else {
        dex.class_defs
            .iter()
            .enumerate()
            .filter(|(index, _)| !dex.class_def_is_shadowed(*index))
            .map(|(_, class_def)| decompile(class_def))
            .collect()
    };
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

/// Compare two DEX files at class granularity with the default class report
/// (generated `R$*`/synthetic classes folded into a compact summary).
pub fn compare_dex(
    left_bytes: &[u8],
    right_bytes: &[u8],
    context: usize,
    max_hunks: usize,
    mapping: Option<&ProguardMapping>,
) -> Result<TextDiff, String> {
    compare_dex_with_options(
        left_bytes,
        right_bytes,
        context,
        max_hunks,
        mapping,
        DexCompareOptions::default(),
    )
}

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
/// - caps the number of changed classes included in the text report;
/// - by default folds generated resource/synthetic classes so resource ID churn
///   does not bury application code changes.
///
/// Every actual class-level change is still summarized. For small APKs, full
/// source is kept for one-sided classes as before.
pub fn compare_dex_with_options(
    left_bytes: &[u8],
    right_bytes: &[u8],
    context: usize,
    max_hunks: usize,
    mapping: Option<&ProguardMapping>,
    options: DexCompareOptions,
) -> Result<TextDiff, String> {
    let left_dex =
        DexFile::parse(left_bytes, None).map_err(|error| format!("DEX parse (left): {error:?}"))?;
    let right_dex = DexFile::parse(right_bytes, None)
        .map_err(|error| format!("DEX parse (right): {error:?}"))?;
    let left_model = DexSemanticModel::build_from_dex(&left_dex, left_bytes, mapping)?;
    let right_model = DexSemanticModel::build_from_dex(&right_dex, right_bytes, mapping)?;
    let mut left_classes = class_indices(&left_dex, mapping, &left_model);
    let mut right_classes = class_indices(&right_dex, mapping, &right_model);

    let (ignored_left, ignored_right) = if options.generated == DexGeneratedClasses::Ignore {
        let ignored_left = left_classes
            .keys()
            .filter(|key| class_is_generated(&left_model, key))
            .count();
        let ignored_right = right_classes
            .keys()
            .filter(|key| class_is_generated(&right_model, key))
            .count();
        left_classes.retain(|key, _| !class_is_generated(&left_model, key));
        right_classes.retain(|key, _| !class_is_generated(&right_model, key));
        (ignored_left, ignored_right)
    } else {
        (0, 0)
    };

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

    let only_left_all: Vec<String> = left_classes
        .keys()
        .filter(|key| !paired_left.contains(*key))
        .cloned()
        .collect();
    let only_right_all: Vec<String> = right_classes
        .keys()
        .filter(|key| !paired_right.contains(*key))
        .cloned()
        .collect();
    let changed_all: Vec<DexClassPair> = pairs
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

    let fold = options.generated == DexGeneratedClasses::Fold;
    let (changed_folded, changed, only_left_folded, only_left, only_right_folded, only_right) =
        if fold {
            let (changed_folded, changed): (Vec<_>, Vec<_>) =
                changed_all.into_iter().partition(|pair| {
                    class_is_generated(&left_model, &pair.left_key)
                        || class_is_generated(&right_model, &pair.right_key)
                });
            let (only_left_folded, only_left): (Vec<_>, Vec<_>) = only_left_all
                .into_iter()
                .partition(|key| class_is_generated(&left_model, key));
            let (only_right_folded, only_right): (Vec<_>, Vec<_>) = only_right_all
                .into_iter()
                .partition(|key| class_is_generated(&right_model, key));
            (
                changed_folded,
                changed,
                only_left_folded,
                only_left,
                only_right_folded,
                only_right,
            )
        } else {
            (
                Vec::new(),
                changed_all,
                Vec::new(),
                only_left_all,
                Vec::new(),
                only_right_all,
            )
        };
    let changed_total = changed.len() + changed_folded.len();
    let only_left_total = only_left.len() + only_left_folded.len();
    let only_right_total = only_right.len() + only_right_folded.len();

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
    let total = left_classes.len() + only_right_total;
    let mut summary = format!(
        "// DEX class summary: total={} common={} changed={} only-left={} only-right={}\n\
         // unchanged classes are omitted from this report\n",
        total,
        pairs.len(),
        changed_total,
        only_left_total,
        only_right_total
    );
    if !left_full_source || !right_full_source {
        summary.push_str(
            "// large one-sided class sets are listed by descriptor; class bodies are omitted\n",
        );
    }
    if options.generated == DexGeneratedClasses::Ignore && (ignored_left + ignored_right > 0) {
        summary.push_str(&format!(
            "// generated classes ignored: left={ignored_left} right={ignored_right}\n"
        ));
    }
    if fold
        && changed_total + only_left_total + only_right_total > 0
        && (!changed_folded.is_empty()
            || !only_left_folded.is_empty()
            || !only_right_folded.is_empty())
    {
        let (mut resource, mut synthetic) = (0usize, 0usize);
        for pair in &changed_folded {
            add_generated_kind(&left_model, &pair.left_key, &mut resource, &mut synthetic);
        }
        for key in &only_left_folded {
            add_generated_kind(&left_model, key, &mut resource, &mut synthetic);
        }
        for key in &only_right_folded {
            add_generated_kind(&right_model, key, &mut resource, &mut synthetic);
        }
        summary.push_str(&format!(
            "// generated classes summarized: changed={} only-left={} only-right={} (resource={resource}, synthetic={synthetic}); pass --include-dex-generated to expand\n",
            changed_folded.len(),
            only_left_folded.len(),
            only_right_folded.len(),
        ));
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
    if !only_left_folded.is_empty() {
        let header = format!(
            "// generated classes only in left: {}\n",
            only_left_folded.len()
        );
        left_view.push_str(&header);
        right_view.push_str(&header);
        for key in only_left_folded.iter().take(MAX_LISTED_CLASSES) {
            if let Some(class) = left_classes.get(key) {
                left_view.push_str("// ");
                left_view.push_str(&class_label(&class.descriptor, mapping));
                left_view.push_str(" [generated]\n");
            }
        }
        if only_left_folded.len() > MAX_LISTED_CLASSES {
            let note = format!(
                "// ... {} more generated only-left classes\n",
                only_left_folded.len() - MAX_LISTED_CLASSES
            );
            left_view.push_str(&note);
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
    if !only_right_folded.is_empty() {
        let header = format!(
            "// generated classes only in right: {}\n",
            only_right_folded.len()
        );
        left_view.push_str(&header);
        right_view.push_str(&header);
        for key in only_right_folded.iter().take(MAX_LISTED_CLASSES) {
            if let Some(class) = right_classes.get(key) {
                right_view.push_str("// ");
                right_view.push_str(&class_label(&class.descriptor, mapping));
                right_view.push_str(" [generated]\n");
            }
        }
        if only_right_folded.len() > MAX_LISTED_CLASSES {
            let note = format!(
                "// ... {} more generated only-right classes\n",
                only_right_folded.len() - MAX_LISTED_CLASSES
            );
            right_view.push_str(&note);
        }
    }

    if !changed_folded.is_empty() {
        let (mut resource, mut synthetic) = (0usize, 0usize);
        for pair in &changed_folded {
            add_generated_kind(&left_model, &pair.left_key, &mut resource, &mut synthetic);
        }
        left_view.push_str(&format!(
            "// folded generated changes (left): {} (resource={resource}, synthetic={synthetic}; use --include-dex-generated to show details)\n",
            changed_folded.len()
        ));
        right_view.push_str(&format!(
            "// folded generated changes (right): {} (resource={resource}, synthetic={synthetic}; use --include-dex-generated to show details)\n",
            changed_folded.len()
        ));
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

    let detail_truncated = changed.len() > MAX_CHANGED_CLASSES
        || !left_full_source
        || !right_full_source
        || only_left_folded.len() > MAX_LISTED_CLASSES
        || only_right_folded.len() > MAX_LISTED_CLASSES;
    let mut diff =
        text::compare_text_options(&left_view, &right_view, context, max_hunks, false, false);
    diff.truncated |= detail_truncated;
    diff.format = "dex-java".to_string();
    diff.encoding_left = "utf-8".to_string();
    diff.encoding_right = "utf-8".to_string();
    Ok(diff)
}

fn class_is_generated(model: &DexSemanticModel, key: &str) -> bool {
    model
        .classes
        .get(key)
        .is_some_and(ClassSemantics::is_generated_class)
}

fn add_generated_kind(
    model: &DexSemanticModel,
    key: &str,
    resource: &mut usize,
    synthetic: &mut usize,
) {
    if let Some(class) = model.classes.get(key) {
        if class.is_resource_class() {
            *resource += 1;
        } else {
            *synthetic += 1;
        }
    }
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
    let decompile = |index: &usize| {
        let class_def = dex.class_defs.get(*index)?;
        let descriptor = dex
            .get_type_descriptor(class_def.class_idx)
            .unwrap_or("L?;")
            .to_string();
        let source = context.decompile(dex, bytes, class_def, &descriptor);
        Some((descriptor, source))
    };
    let classes: Vec<(String, String)> = if crate::parallel::enabled() {
        crate::parallel::run(|| indices.par_iter().filter_map(&decompile).collect())
    } else {
        indices.iter().filter_map(&decompile).collect()
    };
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
