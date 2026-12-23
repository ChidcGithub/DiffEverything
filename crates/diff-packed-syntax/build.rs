use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("out dir"));
    let manifest_path = manifest.join("c").join("languages.txt");
    println!("cargo:rerun-if-changed={}", manifest_path.display());
    let text = fs::read_to_string(&manifest_path).expect("languages manifest");
    let mut enabled = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() != 10 {
            panic!("invalid languages.txt line: {line}");
        }
        let id = parts[0];
        let feature = parts[1];
        let env_name = format!(
            "CARGO_FEATURE_{}",
            feature.to_ascii_uppercase().replace('-', "_")
        );
        if env::var_os(&env_name).is_some() {
            enabled.push(Parts {
                id: id.to_string(),
                cid: parts[2].to_string(),
                lex_fn: parts[3].to_string(),
                keyword_lex_fn: parts[4].to_string(),
                scanner: [
                    parts[5].to_string(),
                    parts[6].to_string(),
                    parts[7].to_string(),
                    parts[8].to_string(),
                    parts[9].to_string(),
                ],
            });
        }
    }

    let mut build = cc::Build::new();
    build.std("c11");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        build.flag("-utf-8");
    }
    build.include(manifest.join("include"));
    build.file(manifest.join("c").join("runtime.c"));
    build.include(manifest.join("c"));

    let mut specs = String::new();
    specs.push_str("#include \"runtime.h\"\n#include <stddef.h>\n\n");
    let mut declared: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for lang in &enabled {
        let lexer = manifest
            .join("c")
            .join("lexers")
            .join(format!("{}.c", lang.id));
        println!("cargo:rerun-if-changed={}", lexer.display());
        build.file(&lexer);
        if declared.insert(lang.lex_fn.clone()) {
            specs.push_str(&format!(
                "extern bool {}(TSLexer *, TSStateId);\n",
                lang.lex_fn
            ));
        }
        if lang.keyword_lex_fn != "-" && declared.insert(lang.keyword_lex_fn.clone()) {
            specs.push_str(&format!(
                "extern bool {}(TSLexer *, TSStateId);\n",
                lang.keyword_lex_fn
            ));
        }
        let scanner_dir = manifest.join("c").join("scanners").join(&lang.id);
        let scanner_path = scanner_dir.join("scanner.c");
        if lang.scanner[0] != "-" && scanner_path.exists() {
            println!("cargo:rerun-if-changed={}", scanner_path.display());
            build.file(&scanner_path);
            build.include(&scanner_dir);
            let signatures = [
                "extern void *{} (void);",
                "extern void {} (void *);",
                "extern bool {} (void *, TSLexer *, const bool *);",
                "extern unsigned {} (void *, char *);",
                "extern void {} (void *, const char *, unsigned);",
            ];
            for (name, signature) in lang.scanner.iter().zip(signatures.iter()) {
                if declared.insert(name.clone()) {
                    specs.push_str(&format!("{}\n", signature.replace("{}", name)));
                }
            }
        }
        let ops_name = format!("de_ops_{}", lang.cid.replace('-', "_"));
        specs.push_str(&format!("static const DeLangOps {ops_name} = {{\n"));
        specs.push_str(&format!("  .lex_fn = {},\n", lang.lex_fn));
        if lang.keyword_lex_fn == "-" {
            specs.push_str("  .keyword_lex_fn = NULL,\n");
        } else {
            specs.push_str(&format!("  .keyword_lex_fn = {},\n", lang.keyword_lex_fn));
        }
        if lang.scanner[0] != "-" && scanner_path.exists() {
            let fields = [
                "scanner_create",
                "scanner_destroy",
                "scanner_scan",
                "scanner_serialize",
                "scanner_deserialize",
            ];
            for (field, name) in fields.iter().zip(lang.scanner.iter()) {
                specs.push_str(&format!("  .{field} = {name},\n"));
            }
        } else {
            for field in [
                "scanner_create",
                "scanner_destroy",
                "scanner_scan",
                "scanner_serialize",
                "scanner_deserialize",
            ] {
                specs.push_str(&format!("  .{field} = NULL,\n"));
            }
        }
        specs.push_str("};\n");
        let cid = lang.cid.replace('-', "_");
        specs.push_str(&format!("static const TSLanguage *de_ptr_{cid} = NULL;\n"));
        specs.push_str(&format!(
            "int de_init_{cid}(const unsigned char *blob, size_t len) {{\n"
        ));
        specs.push_str(&format!(
            "  if (!de_ptr_{cid}) de_ptr_{cid} = de_language_build(blob, len, &{ops_name});\n"
        ));
        specs.push_str(&format!("  return de_ptr_{cid} != NULL;\n}}\n"));
        specs.push_str(&format!(
            "const void *de_language_fn_{cid}(void) {{ return (const void *)de_ptr_{cid}; }}\n\n"
        ));
    }
    let specs_path = out_dir.join("specs.c");
    fs::write(&specs_path, specs).expect("write specs.c");
    build.file(&specs_path);
    build.compile("diff_packed_syntax_c");
}

struct Parts {
    id: String,
    cid: String,
    lex_fn: String,
    keyword_lex_fn: String,
    scanner: [String; 5],
}
