use serde_json::Value;
#[cfg(feature = "remote")]
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
#[cfg(feature = "remote")]
use std::process::Stdio;
use std::process::{Command, Output};
#[cfg(feature = "remote")]
use std::time::Duration;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

fn run(args: &[&Path]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_diff-everything"));
    for arg in args {
        command.arg(arg);
    }
    command.output().expect("failed to run diff-everything")
}

fn run_str(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_diff-everything"))
        .args(args)
        .output()
        .expect("failed to run diff-everything")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn fix_dex_checksum(bytes: &mut [u8]) {
    let mut a = 1u32;
    let mut b = 0u32;
    for byte in &bytes[12..] {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    bytes[8..12].copy_from_slice(&((b << 16) | a).to_le_bytes());
}

#[test]
fn head_last_and_filter_select_text_content() {
    let dir = tempfile::tempdir().unwrap();
    let old_path = dir.path().join("old.txt");
    let new_path = dir.path().join("new.txt");
    std::fs::write(&old_path, "alpha\nbeta\ngamma\ndelta\n").unwrap();
    std::fs::write(&new_path, "alpha2\nbeta2\ngamma2\ndelta2\n").unwrap();
    let old = old_path.to_str().unwrap();
    let new = new_path.to_str().unwrap();

    let head = run_str(&[old, new, "--no-color", "--head", "2", "--context", "0"]);
    assert_eq!(head.status.code(), Some(1));
    let head_text = stdout(&head);
    assert!(head_text.contains("-alpha"), "{head_text}");
    assert!(head_text.contains("-beta"), "{head_text}");
    assert!(!head_text.contains("delta"), "{head_text}");
    assert!(
        head_text.contains("text lines capped by display selection"),
        "{head_text}"
    );

    let last = run_str(&[old, new, "--no-color", "--last", "2", "--context", "0"]);
    let last_text = stdout(&last);
    assert!(last_text.contains("+gamma2"), "{last_text}");
    assert!(last_text.contains("+delta2"), "{last_text}");
    assert!(!last_text.contains("alpha"), "{last_text}");

    let filtered = run_str(&[
        old,
        new,
        "--no-color",
        "--filter",
        "gamma",
        "--context",
        "0",
    ]);
    let filtered_text = stdout(&filtered);
    assert!(filtered_text.contains("-gamma"), "{filtered_text}");
    assert!(filtered_text.contains("+gamma2"), "{filtered_text}");
    assert!(!filtered_text.contains("alpha"), "{filtered_text}");
    assert!(!filtered_text.contains("delta"), "{filtered_text}");
}

#[test]
fn filter_selects_paths_in_directories() {
    let output = run_str(&[
        fixture("dir/left").to_str().unwrap(),
        fixture("dir/right").to_str().unwrap(),
        "--no-color",
        "--filter",
        "README",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let text = stdout(&output);
    assert!(text.contains("README.md"), "{text}");
    assert!(!text.contains("main.rs"), "{text}");
}

#[test]
fn filter_limits_json_hunks_and_head_rejects_zero() {
    let dir = tempfile::tempdir().unwrap();
    let old_path = dir.path().join("old.txt");
    let new_path = dir.path().join("new.txt");
    std::fs::write(&old_path, "alpha\nbeta\ngamma\n").unwrap();
    std::fs::write(&new_path, "alpha2\nbeta2\ngamma2\n").unwrap();
    let output = run_str(&[
        old_path.to_str().unwrap(),
        new_path.to_str().unwrap(),
        "--format",
        "json",
        "--filter",
        "gamma",
        "--context",
        "0",
    ]);
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let lines = value["root"]["body"]["hunks"][0]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["text"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(lines, vec!["gamma", "gamma2"]);

    let zero = run_str(&[
        old_path.to_str().unwrap(),
        new_path.to_str().unwrap(),
        "--head",
        "0",
    ]);
    assert_eq!(zero.status.code(), Some(2));
    assert!(stderr(&zero).contains("at least 1"), "{}", stderr(&zero));
}

#[test]
fn concise_is_the_default_detail_mode() {
    let dir = tempfile::tempdir().unwrap();
    let old_path = dir.path().join("old.txt");
    let new_path = dir.path().join("new.txt");
    std::fs::write(&old_path, "DEFAULT-CONTEXT\nold\n").unwrap();
    std::fs::write(&new_path, "DEFAULT-CONTEXT\nnew\n").unwrap();
    let output = run_str(&[
        old_path.to_str().unwrap(),
        new_path.to_str().unwrap(),
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let text = stdout(&output);
    assert!(!text.contains("DEFAULT-CONTEXT"), "{text}");
    assert!(text.contains("-old"), "{text}");
    assert!(text.contains("+new"), "{text}");
}

#[test]
fn full_detail_decompiles_apk_dex_with_yes() {
    let output = run_str(&[
        fixture("apk/code-old.apk").to_str().unwrap(),
        fixture("apk/code-new.apk").to_str().unwrap(),
        "--detail",
        "full",
        "-y",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("classes.dex dex-java"), "{text}");
    assert!(text.contains("class Lc/k/BuildConfig;"), "{text}");
}

#[test]
fn full_detail_decompiles_apk_dex_without_yes() {
    let output = run_str(&[
        fixture("apk/code-old.apk").to_str().unwrap(),
        fixture("apk/code-new.apk").to_str().unwrap(),
        "--detail",
        "full",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("classes.dex dex-java"), "{text}");
    assert!(text.contains("class Lc/k/BuildConfig;"), "{text}");
    assert!(
        !stderr(&output).contains("stdin is not a terminal"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn mapping_option_applies_to_apk_dex() {
    let dir = tempfile::tempdir().unwrap();
    let mapping = dir.path().join("mapping.txt");
    std::fs::write(&mapping, "com.example.BuildConfig -> c.k.BuildConfig:\n").unwrap();
    let output = run_str(&[
        fixture("apk/code-old.apk").to_str().unwrap(),
        fixture("apk/code-new.apk").to_str().unwrap(),
        "--detail",
        "full",
        "-y",
        "--mapping",
        mapping.to_str().unwrap(),
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("// class Lc/k/BuildConfig; -> Lcom/example/BuildConfig;"),
        "{text}"
    );
}

#[test]
fn full_detail_no_decompile_skips_code_decompilation() {
    let output = run_str(&[
        fixture("apk/code-old.apk").to_str().unwrap(),
        fixture("apk/code-new.apk").to_str().unwrap(),
        "--detail",
        "full",
        "--no-decompile",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(!text.contains("dex-java"), "{text}");
    assert!(!text.contains("decompiled code"), "{text}");
}

#[test]
fn split_decompile_flags_preserve_the_other_language_path() {
    // Disabling native disassembly keeps the embedded DEX comparison.
    let dex_only = run_str(&[
        fixture("apk/code-old.apk").to_str().unwrap(),
        fixture("apk/code-new.apk").to_str().unwrap(),
        "--detail",
        "full",
        "--no-native-disasm",
        "--no-color",
    ]);
    assert_eq!(dex_only.status.code(), Some(1), "{}", stderr(&dex_only));
    let dex_text = stdout(&dex_only);
    assert!(dex_text.contains("classes.dex dex-java"), "{dex_text}");

    // Disabling DEX decompilation keeps native disassembly.
    let native_only = run_str(&[
        fixture("apk/native-old.apk").to_str().unwrap(),
        fixture("apk/native-new.apk").to_str().unwrap(),
        "--detail",
        "full",
        "--no-dex-decompile",
        "-y",
        "--no-color",
    ]);
    assert_eq!(
        native_only.status.code(),
        Some(1),
        "{}",
        stderr(&native_only)
    );
    let native_text = stdout(&native_only);
    assert!(
        native_text.contains("decompiled code (embedded)"),
        "{native_text}"
    );
    assert!(
        native_text.contains("Disassembly of section .text:"),
        "{native_text}"
    );
    assert!(!native_text.contains("dex-java"), "{native_text}");

    // Disabling DEX decompilation on a DEX-changing APK falls back to binary.
    let dex_disabled = run_str(&[
        fixture("apk/code-old.apk").to_str().unwrap(),
        fixture("apk/code-new.apk").to_str().unwrap(),
        "--detail",
        "full",
        "--no-dex-decompile",
        "-y",
        "--no-color",
    ]);
    assert_eq!(
        dex_disabled.status.code(),
        Some(1),
        "{}",
        stderr(&dex_disabled)
    );
    let disabled_text = stdout(&dex_disabled);
    assert!(!disabled_text.contains("dex-java"), "{disabled_text}");
    assert!(disabled_text.contains("classes.dex"), "{disabled_text}");
}

#[test]
fn dex_generated_class_flags_control_resource_noise() {
    let dir = tempfile::tempdir().unwrap();
    let old_path = dir.path().join("old.dex");
    let new_path = dir.path().join("new.dex");
    let left = std::fs::read(fixture("dex/test1.dex")).unwrap();
    let mut right = left.clone();
    let pattern = 0x7f04_0000u32.to_le_bytes();
    let position = right
        .windows(pattern.len())
        .position(|window| window == pattern)
        .expect("R$string static value");
    right[position..position + 4].copy_from_slice(&0x7e04_0000u32.to_le_bytes());
    fix_dex_checksum(&mut right);
    std::fs::write(&old_path, &left).unwrap();
    std::fs::write(&new_path, &right).unwrap();

    let folded = run_str(&[
        old_path.to_str().unwrap(),
        new_path.to_str().unwrap(),
        "--detail",
        "full",
        "-y",
        "--no-color",
    ]);
    assert_eq!(folded.status.code(), Some(1), "{}", stderr(&folded));
    let folded_text = stdout(&folded);
    assert!(
        folded_text.contains("folded generated changes"),
        "{folded_text}"
    );
    assert!(
        !folded_text.contains("class Lcom/example/R$string;"),
        "{folded_text}"
    );

    let included = run_str(&[
        old_path.to_str().unwrap(),
        new_path.to_str().unwrap(),
        "--detail",
        "full",
        "-y",
        "--include-dex-generated",
        "--no-color",
    ]);
    assert_eq!(included.status.code(), Some(1), "{}", stderr(&included));
    let included_text = stdout(&included);
    assert!(
        included_text.contains("class Lcom/example/R$string;"),
        "{included_text}"
    );

    let ignored = run_str(&[
        old_path.to_str().unwrap(),
        new_path.to_str().unwrap(),
        "--detail",
        "full",
        "-y",
        "--ignore-dex-generated",
        "--no-color",
    ]);
    assert_eq!(ignored.status.code(), Some(0), "{}", stderr(&ignored));

    let conflict = run_str(&[
        old_path.to_str().unwrap(),
        new_path.to_str().unwrap(),
        "--include-dex-generated",
        "--ignore-dex-generated",
    ]);
    assert_eq!(conflict.status.code(), Some(2), "{}", stderr(&conflict));
}

#[test]
fn full_detail_decompiles_apk_native_libs() {
    let output = run_str(&[
        fixture("apk/native-old.apk").to_str().unwrap(),
        fixture("apk/native-new.apk").to_str().unwrap(),
        "--detail",
        "full",
        "-y",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("lib/x86_64/libhello.so"), "{text}");
    assert!(text.contains("decompiled code (embedded)"), "{text}");
    assert!(text.contains("Disassembly of section .text:"), "{text}");
}

#[test]
fn full_detail_decompiles_executables_with_yes() {
    let output = run_str(&[
        fixture("executable/hello-old").to_str().unwrap(),
        fixture("executable/hello-new").to_str().unwrap(),
        "--detail",
        "full",
        "-y",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("decompiled code"), "{text}");
    assert!(text.contains("Disassembly of section .text:"), "{text}");
}

#[test]
fn full_detail_without_yes_skips_decompile_when_noninteractive() {
    let output = run_str(&[
        fixture("executable/hello-old").to_str().unwrap(),
        fixture("executable/hello-new").to_str().unwrap(),
        "--detail",
        "full",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(!stdout(&output).contains("decompiled code"));
    assert!(
        stderr(&output).contains("stdin is not a terminal"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn quiet_still_writes_an_explicit_output_file() {
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("report.json");
    let output = run_str(&[
        fixture("text/old.txt").to_str().unwrap(),
        fixture("text/new.txt").to_str().unwrap(),
        "--format",
        "json",
        "--quiet",
        "--output",
        report.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stdout(&output).is_empty());
    let value: Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    assert_eq!(value["status"], "different");
}

#[test]
fn binary_three_way_merge_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let output_path = dir.path().join("merged.bin");
    let output = run_str(&[
        "--base",
        fixture("binary/old.bin").to_str().unwrap(),
        fixture("binary/old.bin").to_str().unwrap(),
        fixture("binary/new.bin").to_str().unwrap(),
        "--merge-output",
        output_path.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("text files only"),
        "{}",
        stderr(&output)
    );
    assert!(!output_path.exists());
}

#[test]
fn quiet_file_merge_still_writes_merge_output() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.txt");
    let left = dir.path().join("left.txt");
    let right = dir.path().join("right.txt");
    let merged = dir.path().join("merged.txt");
    std::fs::write(&base, "a\nb\nc\n").unwrap();
    std::fs::write(&left, "A\nb\nc\n").unwrap();
    std::fs::write(&right, "a\nb\nC\n").unwrap();
    let output = run_str(&[
        "--base",
        base.to_str().unwrap(),
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--merge-output",
        merged.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stdout(&output).is_empty());
    assert_eq!(std::fs::read_to_string(&merged).unwrap(), "A\nb\nC\n");
}

#[test]
fn no_decompile_clears_options_loaded_from_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("session.json");
    let fake_objdump = dir.path().join("fake-objdump");
    std::fs::write(&fake_objdump, b"not an executable").unwrap();

    let save = run_str(&[
        fixture("executable/hello-old").to_str().unwrap(),
        fixture("executable/hello-new").to_str().unwrap(),
        "--detail",
        "full",
        "-y",
        "--objdump",
        fake_objdump.to_str().unwrap(),
        "--save-session",
        session.to_str().unwrap(),
        "--no-color",
    ]);
    assert_eq!(save.status.code(), Some(1), "{}", stderr(&save));

    // The session records external decompilation options. `--no-decompile`
    // must clear them rather than let the saved value bypass the flag.
    let load = run_str(&[
        "--load-session",
        session.to_str().unwrap(),
        "--no-decompile",
        "--no-color",
    ]);
    assert_eq!(load.status.code(), Some(1), "{}", stderr(&load));
    assert!(
        !stderr(&load).contains("decompilation failed"),
        "decompilation ran despite --no-decompile: {}",
        stderr(&load)
    );
    assert!(!stdout(&load).contains("decompiled code"));

    // Without -y and without a terminal, an external tool must not run just
    // because the session remembers it.
    let headless = run_str(&["--load-session", session.to_str().unwrap(), "--no-color"]);
    assert_eq!(headless.status.code(), Some(1), "{}", stderr(&headless));
    assert!(
        !stderr(&headless).contains("decompilation failed"),
        "saved external decompiler ran without approval: {}",
        stderr(&headless)
    );
    assert!(
        stderr(&headless).contains("stdin is not a terminal"),
        "expected an approval skip warning: {}",
        stderr(&headless)
    );

    let concise = run_str(&[
        "--load-session",
        session.to_str().unwrap(),
        "--detail",
        "concise",
        "--no-color",
    ]);
    assert_eq!(concise.status.code(), Some(1), "{}", stderr(&concise));
    assert!(
        !stderr(&concise).contains("decompilation failed"),
        "explicit --detail concise must disable the session's decompile options: {}",
        stderr(&concise)
    );
}

#[test]
fn malformed_odf_documents_fall_back_instead_of_panicking() {
    let dir = tempfile::tempdir().unwrap();
    for extension in ["odt", "odp"] {
        let old = dir.path().join(format!("bad-old.{extension}"));
        let new = dir.path().join(format!("bad-new.{extension}"));
        std::fs::write(&old, "hello\n").unwrap();
        std::fs::write(&new, "world\n").unwrap();
        let output = run_str(&[
            old.to_str().unwrap(),
            new.to_str().unwrap(),
            "--no-progress",
            "--no-color",
        ]);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{extension}: {}",
            stderr(&output)
        );
        assert!(
            !stderr(&output).contains("panicked"),
            "{extension}: {}",
            stderr(&output)
        );
        let text = stdout(&output);
        assert!(text.contains("DIFFERENT"), "{extension}: {text}");
    }
}

#[test]
fn concise_detail_suppresses_equal_context() {
    let dir = tempfile::tempdir().unwrap();
    let old_path = dir.path().join("old.txt");
    let new_path = dir.path().join("new.txt");
    std::fs::write(
        &old_path,
        "KEEP-CONTEXT-LINE\nold-value\nKEEP-CONTEXT-LINE-2\n",
    )
    .unwrap();
    std::fs::write(
        &new_path,
        "KEEP-CONTEXT-LINE\nnew-value\nKEEP-CONTEXT-LINE-2\n",
    )
    .unwrap();
    let old = old_path.to_str().unwrap();
    let new = new_path.to_str().unwrap();

    let full = run_str(&[old, new, "--no-color", "--detail", "full"]);
    let full_text = stdout(&full);
    assert!(full_text.contains("KEEP-CONTEXT-LINE"), "{full_text}");
    assert!(full_text.contains("verdict:"), "{full_text}");
    assert!(full_text.contains("% changed"), "{full_text}");

    let abbreviated_full = run_str(&[old, new, "--no-color", "--d", "f"]);
    let abbreviated_full_text = stdout(&abbreviated_full);
    assert!(
        abbreviated_full_text.contains("KEEP-CONTEXT-LINE"),
        "{abbreviated_full_text}"
    );
    assert!(
        abbreviated_full_text.contains("verdict:"),
        "{abbreviated_full_text}"
    );

    let concise = run_str(&[old, new, "--no-color", "--detail", "concise"]);
    let concise_text = stdout(&concise);
    assert!(
        !concise_text.contains("KEEP-CONTEXT-LINE"),
        "{concise_text}"
    );
    assert!(concise_text.contains("-old-value"), "{concise_text}");
    assert!(concise_text.contains("+new-value"), "{concise_text}");
    assert!(
        !concise_text.contains("verdict:"),
        "concise should only show the verdict for a total change: {concise_text}"
    );
    assert!(
        concise_text.lines().count() < full_text.lines().count(),
        "concise should be shorter"
    );

    let explicit_verdict = run_str(&[old, new, "--no-color", "--verd"]);
    let explicit_verdict_text = stdout(&explicit_verdict);
    assert!(
        explicit_verdict_text.contains("verdict:"),
        "{explicit_verdict_text}"
    );
    assert!(
        explicit_verdict_text.contains("% changed"),
        "{explicit_verdict_text}"
    );

    let verdict_json = run_str(&[old, new, "--format", "json", "--verd"]);
    let verdict_value: Value = serde_json::from_slice(&verdict_json.stdout).unwrap();
    assert!(
        verdict_value["difference_ratio"].as_f64().is_some(),
        "{verdict_value}"
    );
    assert!(verdict_value["verdict"].is_string(), "{verdict_value}");

    let verdict_markdown = run_str(&[old, new, "--format", "markdown", "--verd"]);
    assert!(
        stdout(&verdict_markdown).contains("| Result | **"),
        "{}",
        stdout(&verdict_markdown)
    );

    let verdict_html = run_str(&[old, new, "--format", "html", "--verd"]);
    assert!(
        stdout(&verdict_html).contains("class=\"verdict\""),
        "{}",
        stdout(&verdict_html)
    );

    let abbreviated_concise = run_str(&[old, new, "--no-color", "--d", "c"]);
    let abbreviated_concise_text = stdout(&abbreviated_concise);
    assert!(
        !abbreviated_concise_text.contains("KEEP-CONTEXT-LINE"),
        "{abbreviated_concise_text}"
    );
    assert!(
        abbreviated_concise_text.contains("-old-value"),
        "{abbreviated_concise_text}"
    );

    let abbreviated_summary = run_str(&[old, new, "--no-color", "--sum"]);
    let abbreviated_summary_text = stdout(&abbreviated_summary);
    assert!(
        abbreviated_summary_text.contains("changed paths:"),
        "{abbreviated_summary_text}"
    );
    assert!(
        !abbreviated_summary_text.contains("-old-value"),
        "{abbreviated_summary_text}"
    );

    let custom = run_str(&[old, new, "--no-color", "--detail", "1"]);
    assert_eq!(custom.status.code(), Some(1), "{}", stderr(&custom));
    assert!(
        stdout(&custom).contains("-old-value"),
        "{}",
        stdout(&custom)
    );

    let invalid = run_str(&[old, new, "--detail", "0"]);
    assert_eq!(invalid.status.code(), Some(2), "{}", stderr(&invalid));
    assert!(
        stderr(&invalid).contains("positive number"),
        "{}",
        stderr(&invalid)
    );
}

fn pe_with_section_name(bytes: &[u8], name: &[u8; 8]) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    let pe = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
    let optional_size = u16::from_le_bytes(bytes[pe + 20..pe + 22].try_into().unwrap()) as usize;
    let section_table = pe + 24 + optional_size;
    bytes[section_table..section_table + 8].copy_from_slice(name);
    bytes
}

fn zip_bytes_with_comment(entries: &[(&str, &[u8])], comment: &str) -> Vec<u8> {
    use std::io::Write as _;
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    writer.set_comment(comment);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, data) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    zip_bytes_with_comment(entries, "")
}

#[test]
fn zip_comments_are_compared() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.zip");
    let right = dir.path().join("right.zip");
    std::fs::write(
        &left,
        zip_bytes_with_comment(&[("a.txt", b"same\n")], "old comment"),
    )
    .unwrap();
    std::fs::write(
        &right,
        zip_bytes_with_comment(&[("a.txt", b"same\n")], "new comment"),
    )
    .unwrap();
    let output = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stdout(&output).contains(ZIP_COMMENT_MARKER),
        "{}",
        stdout(&output)
    );

    std::fs::write(
        &right,
        zip_bytes_with_comment(&[("a.txt", b"same\n")], "old comment"),
    )
    .unwrap();
    let equal = run_str(&[left.to_str().unwrap(), right.to_str().unwrap(), "--quiet"]);
    assert_eq!(equal.status.code(), Some(0), "{}", stderr(&equal));
}

const ZIP_COMMENT_MARKER: &str = ".__diff_everything_zip_comment__";

#[test]
fn max_depth_limits_nested_archives_and_validates_zero() {
    let dir = tempfile::tempdir().unwrap();
    let inner_left = zip_bytes(&[(
        "a.txt", b"old
",
    )]);
    let inner_right = zip_bytes(&[(
        "a.txt", b"new
",
    )]);
    let left = dir.path().join("left.zip");
    let right = dir.path().join("right.zip");
    std::fs::write(&left, zip_bytes(&[("inner.zip", &inner_left)])).unwrap();
    std::fs::write(&right, zip_bytes(&[("inner.zip", &inner_right)])).unwrap();

    let limited = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--detail",
        "full",
        "--max-depth",
        "1",
        "--no-color",
    ]);
    // The nested payload was not read, so this is indeterminate (exit 3)
    // rather than a proven difference.
    assert_eq!(limited.status.code(), Some(3), "{}", stderr(&limited));
    let text = stdout(&limited);
    assert!(
        text.contains("nested archive depth limit reached"),
        "{text}"
    );

    let zero = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--max-depth",
        "0",
    ]);
    assert_eq!(zero.status.code(), Some(2));
    assert!(
        stderr(&zero).contains("between 1 and 1024"),
        "{}",
        stderr(&zero)
    );
}

#[test]
fn inflight_budget_is_configurable_and_disablable() {
    // Identical text files compare equal under a tiny gate, with the gate
    // disabled, and with --no-limits (which disables it implicitly).
    let tiny = run_str(&[
        fixture("text/old.txt").to_str().unwrap(),
        fixture("text/old.txt").to_str().unwrap(),
        "--max-inflight-bytes",
        "1024",
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(tiny.status.code(), Some(0), "{}", stderr(&tiny));

    let disabled = run_str(&[
        fixture("text/old.txt").to_str().unwrap(),
        fixture("text/old.txt").to_str().unwrap(),
        "--max-inflight-bytes",
        "0",
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(disabled.status.code(), Some(0), "{}", stderr(&disabled));

    let conflict = run_str(&[
        fixture("text/old.txt").to_str().unwrap(),
        fixture("text/old.txt").to_str().unwrap(),
        "--no-limits",
        "--max-inflight-bytes",
        "1024",
    ]);
    assert_eq!(conflict.status.code(), Some(2), "{}", stderr(&conflict));
    assert!(
        stderr(&conflict).contains("cannot be used with"),
        "{}",
        stderr(&conflict)
    );
}

#[test]
fn exit_code_3_when_equal_but_truncated() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    for index in 0..3 {
        std::fs::write(
            left.join(format!("file{index}.txt")),
            format!("same {index}\n"),
        )
        .unwrap();
        std::fs::write(
            right.join(format!("file{index}.txt")),
            format!("same {index}\n"),
        )
        .unwrap();
    }

    let truncated = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--max-entries",
        "1",
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(truncated.status.code(), Some(3), "{}", stderr(&truncated));
    let truncated_text = stdout(&truncated);
    assert!(truncated_text.contains("TRUNCATED"), "{truncated_text}");
    assert!(
        truncated_text.contains("input truncated by limits; skipped input is not counted"),
        "{truncated_text}"
    );
    let summary_at = truncated_text.find("summary:").expect("summary line");
    let completeness_at = truncated_text
        .find("completeness:")
        .expect("completeness line");
    assert!(
        completeness_at > summary_at,
        "completeness notice should sit next to the summary: {truncated_text}"
    );
    assert!(
        truncated_text.contains("input: "),
        "limit reason should be shown near the summary: {truncated_text}"
    );
    assert!(
        truncated_text.contains("input truncated by limits"),
        "{truncated_text}"
    );

    let json = stdout(&run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--max-entries",
        "1",
        "--format",
        "json",
        "--no-color",
        "--no-progress",
    ]));
    assert!(json.contains("\"completeness\""), "{json}");
    assert!(json.contains("truncated"), "{json}");

    let complete = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--no-entry-limit",
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(complete.status.code(), Some(0), "{}", stderr(&complete));
    assert!(
        !stdout(&complete).contains("TRUNCATED"),
        "{}",
        stdout(&complete)
    );
}

#[test]
fn detail_truncation_is_labeled_separately_from_skipped_input() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.csv");
    let right = dir.path().join("right.csv");
    std::fs::write(&left, "id,name\n1,Alice\n2,Bob\n3,Carol\n").unwrap();
    std::fs::write(&right, "id,name\n1,Alicia\n2,Robert\n3,Caroline\n").unwrap();

    let ansi = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--detail",
        "full",
        "--max-table-rows",
        "1",
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(ansi.status.code(), Some(1), "{}", stderr(&ansi));
    let text = stdout(&ansi);
    assert!(text.contains("DETAIL TRUNCATED"), "{text}");
    assert!(text.contains("all input was compared"), "{text}");
    assert!(
        text.contains("table changed rows capped (--max-table-rows)"),
        "{text}"
    );
    assert!(
        !text.contains("part of the input was skipped by limits"),
        "{text}"
    );

    let json = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--detail",
        "full",
        "--max-table-rows",
        "1",
        "--format",
        "json",
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(json.status.code(), Some(1), "{}", stderr(&json));
    let report: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(report["completeness"], "detail_truncated", "{report:#}");
}

#[test]
fn exit_codes_match_diff_convention() {
    let equal = run(&[&fixture("text/old.txt"), &fixture("text/old.txt")]);
    assert_eq!(equal.status.code(), Some(0));

    let different = run(&[&fixture("text/old.txt"), &fixture("text/new.txt")]);
    assert_eq!(different.status.code(), Some(1));

    let missing = run(&[Path::new("does-not-exist"), &fixture("text/new.txt")]);
    assert_eq!(missing.status.code(), Some(2));
    let error = stderr(&missing);
    assert!(error.contains("input not found"), "{error}");
    assert!(error.contains("does-not-exist"), "{error}");
    assert!(error.contains("hint:"), "{error}");
    assert!(!error.contains("I/O error"), "{error}");

    let missing_right = run(&[&fixture("text/old.txt"), Path::new("does-not-exist")]);
    assert_eq!(missing_right.status.code(), Some(2));
    let error = stderr(&missing_right);
    assert!(error.contains("right: does-not-exist"), "{error}");
}

#[test]
fn sync_rejects_remote_inputs() {
    let right = fixture("dir/right");
    let output = run_str(&[
        "webdav://example.invalid/left",
        right.to_str().unwrap(),
        "--sync",
        "mirror-left-to-right",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("local paths only"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn json_output_is_machine_readable() {
    let output = run_str(&[
        fixture("json/old.json").to_str().unwrap(),
        fixture("json/new.json").to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["schema_version"], "2.0");
    assert_eq!(value["version"], "2.0.3 (Cyprus)");
    assert_eq!(value["status"], "different");
    assert_eq!(value["root"]["body"]["type"], "structured");
    assert_eq!(value["summary"]["structured_changes"], 5);
    assert!(value["verdict"].is_string(), "{value}");
}

#[test]
fn aligns_inserted_json_array_items() {
    let dir = tempfile::tempdir().unwrap();
    let old_path = dir.path().join("old.json");
    let new_path = dir.path().join("new.json");
    std::fs::write(
        &old_path,
        r#"[{"id":1,"name":"alpha"},{"id":2,"name":"beta"},{"id":3,"name":"gamma"}]"#,
    )
    .unwrap();
    std::fs::write(
        &new_path,
        r#"[{"id":0,"name":"zero"},{"id":1,"name":"alpha"},{"id":2,"name":"beta"},{"id":3,"name":"gamma"}]"#,
    )
    .unwrap();
    let output = run(&[
        &old_path,
        &new_path,
        Path::new("--format"),
        Path::new("json"),
        Path::new("--no-color"),
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["summary"]["structured_changes"], 1);
    let changes = report["root"]["body"]["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["kind"], "added");
    assert_eq!(changes[0]["path"], "$[0]");
    assert_eq!(changes[0]["right"]["id"], 0);
}

#[cfg(feature = "lang-rust")]
#[test]
fn graph_mode_reports_precise_changes() {
    let output = run(&[
        &fixture("code/old.rs"),
        &fixture("code/new.rs"),
        Path::new("--mode"),
        Path::new("graph"),
        Path::new("--format"),
        Path::new("json"),
        Path::new("--no-color"),
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["root"]["body"]["type"], "tree");
    assert!(report["root"]["body"]["modified_nodes"].as_u64().unwrap() > 0);
    assert!(
        report["root"]["body"]["chunks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|chunk| chunk["text"]
                .as_str()
                .is_some_and(|text| text.contains("1 -> 2")))
    );
}

#[cfg(feature = "lang-rust")]
#[test]
fn graph_mode_reports_moved_nodes() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.rs");
    let new = dir.path().join("new.rs");
    std::fs::write(&old, "fn main() { foo(); bar(); baz(); }").unwrap();
    std::fs::write(&new, "fn main() { baz(); foo(); bar(); }").unwrap();
    let output = run(&[
        &old,
        &new,
        Path::new("--mode"),
        Path::new("graph"),
        Path::new("--format"),
        Path::new("json"),
        Path::new("--no-color"),
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report["root"]["body"]["moved_nodes"].as_u64().unwrap() > 0);
    assert!(
        report["root"]["body"]["chunks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|chunk| chunk["tag"] == "moved")
    );
}

#[test]
fn name_only_and_quiet() {
    let name_only = run_str(&[
        fixture("dir/left").to_str().unwrap(),
        fixture("dir/right").to_str().unwrap(),
        "--name-only",
    ]);
    assert_eq!(name_only.status.code(), Some(1));
    let text = stdout(&name_only);
    assert!(text.contains("README.md"));
    assert!(text.contains("new-only.txt"));
    assert!(!text.contains("Summary"));

    let quiet = run_str(&[
        fixture("text/old.txt").to_str().unwrap(),
        fixture("text/new.txt").to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(quiet.status.code(), Some(1));
    assert!(quiet.stdout.is_empty());
}

#[cfg(feature = "lang-rust")]
#[test]
fn token_mode_ignores_comments_and_formatting() {
    let output = run_str(&[
        fixture("code/old.rs").to_str().unwrap(),
        fixture("code/new.rs").to_str().unwrap(),
        "--mode",
        "token",
        "--ignore-comments",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let text = stdout(&output);
    assert!(text.contains("rust tokens: +1 -1"), "{text}");
    assert!(text.contains("-1"));
    assert!(text.contains("+2"));
    assert!(!text.contains("+2 -2"));
}

#[test]
fn csv_key_and_excludes() {
    let csv = run_str(&[
        fixture("table/old.csv").to_str().unwrap(),
        fixture("table/new.csv").to_str().unwrap(),
        "--key",
        "id",
        "--no-color",
    ]);
    let text = stdout(&csv);
    assert!(text.contains("~ 1: age: 30 -> 31"), "{text}");
    assert!(text.contains("- 3:"), "{text}");
    assert!(text.contains("+ 4:"), "{text}");

    let excluded = run_str(&[
        fixture("dir/left").to_str().unwrap(),
        fixture("dir/right").to_str().unwrap(),
        "--exclude",
        "*.txt",
        "--no-color",
    ]);
    let text = stdout(&excluded);
    assert!(!text.contains(".txt"), "{text}");
    assert!(text.contains("README.md"), "{text}");
}

#[test]
fn image_heatmap_and_side_by_side_are_written() {
    let dir = tempfile::tempdir().unwrap();
    let heatmap = dir.path().join("heatmap.png");
    let side_by_side = dir.path().join("side-by-side.png");
    let output = run(&[
        &fixture("images/old.png"),
        &fixture("images/new.png"),
        Path::new("--image-heatmap"),
        &heatmap,
        Path::new("--image-side-by-side"),
        &side_by_side,
        Path::new("--quiet"),
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let heatmap_bytes = std::fs::read(&heatmap).unwrap();
    assert!(heatmap_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(heatmap_bytes.len() > 100);
    let side_bytes = std::fs::read(&side_by_side).unwrap();
    assert!(side_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
}

#[test]
fn image_json_reports_changed_regions() {
    let output = run(&[
        &fixture("images/old.png"),
        &fixture("images/new.png"),
        Path::new("--format"),
        Path::new("json"),
        Path::new("--no-color"),
        Path::new("--detail"),
        Path::new("full"),
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let regions = report["root"]["body"]["regions"].as_array().unwrap();
    assert!(!regions.is_empty());
    assert!(regions[0]["width"].as_u64().unwrap() > 0);
    assert_eq!(report["root"]["body"]["regions_truncated"], false);
}

#[test]
fn image_threshold_can_ignore_changes() {
    let tolerant = run(&[
        &fixture("images/old.png"),
        &fixture("images/new.png"),
        Path::new("--image-threshold"),
        Path::new("1.0"),
        Path::new("--quiet"),
    ]);
    assert_eq!(tolerant.status.code(), Some(0), "{}", stderr(&tolerant));

    let invalid = run(&[
        &fixture("images/old.png"),
        &fixture("images/new.png"),
        Path::new("--image-threshold"),
        Path::new("2"),
    ]);
    assert_eq!(invalid.status.code(), Some(2));
    assert!(
        stderr(&invalid).contains("between 0 and 1"),
        "{}",
        stderr(&invalid)
    );
}

#[test]
fn ignore_whitespace_and_case() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.txt");
    let right = dir.path().join("right.txt");
    std::fs::write(&left, "Hello\n    value = 1\n").unwrap();
    std::fs::write(&right, "hello\n\tvalue = 1\n").unwrap();

    let strict = run(&[&left, &right, Path::new("--quiet")]);
    assert_eq!(strict.status.code(), Some(1));

    let relaxed = run(&[
        &left,
        &right,
        Path::new("--ignore-whitespace"),
        Path::new("--ignore-case"),
        Path::new("--quiet"),
    ]);
    assert_eq!(relaxed.status.code(), Some(0), "{}", stderr(&relaxed));
}

#[test]
fn three_way_merge_clean_and_conflict() {
    let clean = run_str(&[
        fixture("merge/left.txt").to_str().unwrap(),
        fixture("merge/right.txt").to_str().unwrap(),
        "--base",
        fixture("merge/base.txt").to_str().unwrap(),
    ]);
    assert_eq!(clean.status.code(), Some(0));
    let text = stdout(&clean);
    assert!(text.contains("left one"));
    assert!(text.contains("right three"));

    let conflict = run_str(&[
        fixture("merge/conflict_left.txt").to_str().unwrap(),
        fixture("merge/conflict_right.txt").to_str().unwrap(),
        "--base",
        fixture("merge/base.txt").to_str().unwrap(),
    ]);
    assert_eq!(conflict.status.code(), Some(1));
    let text = stdout(&conflict);
    assert!(text.contains("<<<<<<< ours"));
    assert!(text.contains(">>>>>>> theirs"));
}

#[test]
fn folder_three_way_merge_with_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let ours = dir.path().join("ours");
    let theirs = dir.path().join("theirs");
    let merged = dir.path().join("merged");
    for root in [&base, &ours, &theirs] {
        std::fs::create_dir_all(root).unwrap();
    }
    for root in [&base, &ours, &theirs] {
        std::fs::write(root.join("clean.txt"), "base\n").unwrap();
        std::fs::write(root.join("both.txt"), "base\n").unwrap();
    }
    std::fs::write(ours.join("clean.txt"), "base\n").unwrap();
    std::fs::write(theirs.join("clean.txt"), "theirs\n").unwrap();
    std::fs::write(ours.join("both.txt"), "ours\n").unwrap();
    std::fs::write(theirs.join("both.txt"), "theirs\n").unwrap();

    let output = run_str(&[
        ours.to_str().unwrap(),
        theirs.to_str().unwrap(),
        "--base",
        base.to_str().unwrap(),
        "--merge-output",
        merged.to_str().unwrap(),
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("folder merge:"), "{text}");
    assert!(text.contains("conflict: both.txt"), "{text}");
    assert_eq!(
        std::fs::read_to_string(merged.join("clean.txt")).unwrap(),
        "theirs\n"
    );
    let conflict = std::fs::read_to_string(merged.join("both.txt")).unwrap();
    assert!(conflict.contains("<<<<<<< ours\nours\n"), "{conflict}");
    assert!(conflict.contains(">>>>>>> theirs\n"), "{conflict}");
}

#[test]
fn folder_three_way_merge_clean_exit_zero() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let ours = dir.path().join("ours");
    let theirs = dir.path().join("theirs");
    let merged = dir.path().join("merged");
    for root in [&base, &ours, &theirs] {
        std::fs::create_dir_all(root).unwrap();
    }
    std::fs::write(base.join("a.txt"), "base\n").unwrap();
    std::fs::write(ours.join("a.txt"), "ours\n").unwrap();
    std::fs::write(theirs.join("a.txt"), "base\n").unwrap();

    let output = run_str(&[
        ours.to_str().unwrap(),
        theirs.to_str().unwrap(),
        "--base",
        base.to_str().unwrap(),
        "--merge-output",
        merged.to_str().unwrap(),
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        std::fs::read_to_string(merged.join("a.txt")).unwrap(),
        "ours\n"
    );
    assert!(
        !stdout(&output).contains("conflict:"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn creates_and_applies_single_file_bsdiff() {
    let dir = tempfile::tempdir().unwrap();
    let patch_path = dir.path().join("file.bsdiff");
    let output_path = dir.path().join("applied.bin");
    let created = run(&[
        &fixture("binary/old.bin"),
        &fixture("binary/new.bin"),
        Path::new("--patch-output"),
        &patch_path,
        Path::new("--no-color"),
    ]);
    assert_eq!(created.status.code(), Some(0), "{}", stderr(&created));
    let applied = run(&[
        &fixture("binary/old.bin"),
        Path::new("--apply-patch"),
        &patch_path,
        Path::new("--merge-output"),
        &output_path,
        Path::new("--no-color"),
    ]);
    assert_eq!(applied.status.code(), Some(0), "{}", stderr(&applied));
    assert_eq!(
        std::fs::read(&output_path).unwrap(),
        std::fs::read(fixture("binary/new.bin")).unwrap()
    );
}

#[test]
fn creates_and_applies_pure_rust_hdiff() {
    let dir = tempfile::tempdir().unwrap();
    let patch_path = dir.path().join("rust.hdiff");
    let output_path = dir.path().join("applied.bin");
    let created = run(&[
        &fixture("binary/old.bin"),
        &fixture("binary/new.bin"),
        Path::new("--patch-format"),
        Path::new("hdiff-rust"),
        Path::new("--patch-output"),
        &patch_path,
        Path::new("--no-color"),
    ]);
    assert_eq!(created.status.code(), Some(0), "{}", stderr(&created));
    let applied = run(&[
        &fixture("binary/old.bin"),
        Path::new("--apply-patch"),
        &patch_path,
        Path::new("--merge-output"),
        &output_path,
        Path::new("--no-color"),
    ]);
    assert_eq!(applied.status.code(), Some(0), "{}", stderr(&applied));
    let expected = std::fs::read(fixture("binary/new.bin")).unwrap();
    assert_eq!(std::fs::read(&output_path).unwrap(), expected);

    if let Some(hpatchz) = local_tool("hpatchz") {
        let hpatchz_output = dir.path().join("hpatchz-applied.bin");
        let status = Command::new(hpatchz)
            .args([
                "-f",
                fixture("binary/old.bin").to_str().unwrap(),
                patch_path.to_str().unwrap(),
                hpatchz_output.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(status.success(), "hpatchz rejected the Rust-created patch");
        assert_eq!(std::fs::read(hpatchz_output).unwrap(), expected);
    }
}

#[test]
fn creates_and_applies_pure_rust_dir_hdiff() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old");
    let new = dir.path().join("new");
    let out = dir.path().join("out");
    let patch_path = dir.path().join("dir.hdiff");
    std::fs::create_dir_all(old.join("nested")).unwrap();
    std::fs::create_dir_all(new.join("sub")).unwrap();
    std::fs::write(old.join("keep.txt"), b"old").unwrap();
    std::fs::write(old.join("same.txt"), b"same").unwrap();
    std::fs::write(old.join("remove.txt"), b"remove").unwrap();
    std::fs::write(old.join("nested/old.txt"), b"old nested").unwrap();
    std::fs::write(new.join("keep.txt"), b"new").unwrap();
    std::fs::write(new.join("same.txt"), b"same").unwrap();
    std::fs::write(new.join("added.txt"), b"added").unwrap();
    std::fs::write(new.join("sub/deep.txt"), b"deep").unwrap();

    let created = run(&[
        &old,
        &new,
        Path::new("--patch-format"),
        Path::new("hdiff-rust"),
        Path::new("--patch-output"),
        &patch_path,
        Path::new("--no-color"),
    ]);
    assert_eq!(created.status.code(), Some(0), "{}", stderr(&created));
    let patch_bytes = std::fs::read(&patch_path).unwrap();
    assert!(patch_bytes.starts_with(b"HDIFF19&&fadler64\0"));

    let applied = run(&[
        &old,
        Path::new("--apply-patch"),
        &patch_path,
        Path::new("--merge-output"),
        &out,
        Path::new("--no-color"),
    ]);
    assert_eq!(applied.status.code(), Some(0), "{}", stderr(&applied));
    assert_eq!(std::fs::read(out.join("keep.txt")).unwrap(), b"new");
    assert_eq!(std::fs::read(out.join("same.txt")).unwrap(), b"same");
    assert_eq!(std::fs::read(out.join("added.txt")).unwrap(), b"added");
    assert_eq!(std::fs::read(out.join("sub/deep.txt")).unwrap(), b"deep");
    assert!(!out.join("remove.txt").exists());
    assert!(!out.join("nested/old.txt").exists());

    if let Some(hpatchz) = local_tool("hpatchz") {
        let hpatchz_out = dir.path().join("hpatchz-out");
        let status = Command::new(hpatchz)
            .args([
                "-f",
                old.to_str().unwrap(),
                patch_path.to_str().unwrap(),
                hpatchz_out.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(
            status.success(),
            "hpatchz rejected the Rust-created dir patch"
        );
        assert_eq!(std::fs::read(hpatchz_out.join("keep.txt")).unwrap(), b"new");
        assert_eq!(
            std::fs::read(hpatchz_out.join("same.txt")).unwrap(),
            b"same"
        );
        assert_eq!(
            std::fs::read(hpatchz_out.join("sub/deep.txt")).unwrap(),
            b"deep"
        );
        assert!(!hpatchz_out.join("remove.txt").exists());
    }
}

#[test]
fn creates_and_applies_pure_rust_zstd_dir_hdiff() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old");
    let new = dir.path().join("new");
    let out = dir.path().join("out");
    let patch_path = dir.path().join("dir-zstd.hdiff");
    std::fs::create_dir_all(old.join("nested")).unwrap();
    std::fs::create_dir_all(new.join("sub")).unwrap();
    std::fs::write(old.join("keep.txt"), b"old").unwrap();
    std::fs::write(old.join("same.txt"), b"same").unwrap();
    std::fs::write(old.join("remove.txt"), b"remove").unwrap();
    std::fs::write(old.join("nested/old.txt"), b"old nested").unwrap();
    std::fs::write(new.join("keep.txt"), b"new").unwrap();
    std::fs::write(new.join("same.txt"), b"same").unwrap();
    std::fs::write(new.join("added.txt"), b"added").unwrap();
    std::fs::write(new.join("sub/deep.txt"), b"deep").unwrap();

    let created = run(&[
        &old,
        &new,
        Path::new("--patch-format"),
        Path::new("hdiff-rust"),
        Path::new("--patch-compress"),
        Path::new("zstd"),
        Path::new("--patch-output"),
        &patch_path,
        Path::new("--no-color"),
    ]);
    assert_eq!(created.status.code(), Some(0), "{}", stderr(&created));
    let patch_bytes = std::fs::read(&patch_path).unwrap();
    assert!(patch_bytes.starts_with(b"HDIFF19&zstd&fadler64\0"));

    let applied = run(&[
        &old,
        Path::new("--apply-patch"),
        &patch_path,
        Path::new("--merge-output"),
        &out,
        Path::new("--no-color"),
    ]);
    assert_eq!(applied.status.code(), Some(0), "{}", stderr(&applied));
    assert_eq!(std::fs::read(out.join("keep.txt")).unwrap(), b"new");
    assert_eq!(std::fs::read(out.join("same.txt")).unwrap(), b"same");
    assert_eq!(std::fs::read(out.join("sub/deep.txt")).unwrap(), b"deep");
    assert!(!out.join("remove.txt").exists());

    if let Some(hpatchz) = local_tool("hpatchz") {
        let hpatchz_out = dir.path().join("hpatchz-zstd-out");
        let status = Command::new(hpatchz)
            .args([
                "-f",
                old.to_str().unwrap(),
                patch_path.to_str().unwrap(),
                hpatchz_out.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(
            status.success(),
            "hpatchz rejected the Rust-created zstd dir patch"
        );
        assert_eq!(std::fs::read(hpatchz_out.join("keep.txt")).unwrap(), b"new");
    }
}

#[test]
fn creates_and_applies_pure_rust_zlib_lzma2_bzip2_dir_hdiff() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old");
    let new = dir.path().join("new");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(old.join("keep.txt"), b"old").unwrap();
    std::fs::write(new.join("keep.txt"), b"new").unwrap();
    std::fs::write(new.join("large.txt"), vec![b'L'; 50_000]).unwrap();

    for compression in ["zlib", "lzma2", "bzip2"] {
        let patch_path = dir.path().join(format!("dir-{compression}.hdiff"));
        let out = dir.path().join(format!("out-{compression}"));
        let created = run(&[
            &old,
            &new,
            Path::new("--patch-format"),
            Path::new("hdiff-rust"),
            Path::new("--patch-compress"),
            Path::new(compression),
            Path::new("--patch-output"),
            &patch_path,
            Path::new("--no-color"),
        ]);
        assert_eq!(created.status.code(), Some(0), "{}", stderr(&created));
        let patch_bytes = std::fs::read(&patch_path).unwrap();
        assert!(
            patch_bytes.starts_with(format!("HDIFF19&{compression}&fadler64\0").as_bytes()),
            "{compression}"
        );
        let applied = run(&[
            &old,
            Path::new("--apply-patch"),
            &patch_path,
            Path::new("--merge-output"),
            &out,
            Path::new("--no-color"),
        ]);
        assert_eq!(applied.status.code(), Some(0), "{}", stderr(&applied));
        assert_eq!(std::fs::read(out.join("keep.txt")).unwrap(), b"new");
        assert_eq!(std::fs::read(out.join("large.txt")).unwrap().len(), 50_000);

        if (compression == "lzma2" || compression == "bzip2")
            && let Some(hpatchz) = local_tool("hpatchz")
        {
            let hpatchz_out = dir.path().join(format!("hpatchz-{compression}-out"));
            let status = Command::new(hpatchz)
                .args([
                    "-f",
                    old.to_str().unwrap(),
                    patch_path.to_str().unwrap(),
                    hpatchz_out.to_str().unwrap(),
                ])
                .status()
                .unwrap();
            assert!(
                status.success(),
                "hpatchz rejected the Rust-created {compression} patch"
            );
            assert_eq!(
                std::fs::read(hpatchz_out.join("large.txt")).unwrap().len(),
                50_000
            );
        }
    }
}

#[test]
fn applies_official_dir_patch_with_pure_rust() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old");
    let new = dir.path().join("new");
    std::fs::create_dir_all(old.join("nested")).unwrap();
    std::fs::create_dir_all(new.join("sub")).unwrap();
    std::fs::write(old.join("keep.txt"), b"old").unwrap();
    std::fs::write(old.join("same.txt"), b"same").unwrap();
    std::fs::write(old.join("remove.txt"), b"remove").unwrap();
    std::fs::write(old.join("nested/old.txt"), b"old nested").unwrap();
    std::fs::write(new.join("keep.txt"), b"new").unwrap();
    std::fs::write(new.join("same.txt"), b"same").unwrap();
    std::fs::write(new.join("added.txt"), b"added").unwrap();
    std::fs::write(new.join("sub/deep.txt"), b"deep").unwrap();

    let Some(hdiffz) = local_tool("hdiffz") else {
        return;
    };
    let patch_path = dir.path().join("official.hdiff");
    let out = dir.path().join("out");
    let created = run(&[
        &old,
        &new,
        Path::new("--patch-format"),
        Path::new("hdiff"),
        Path::new("--hdiffz"),
        &hdiffz,
        Path::new("--patch-output"),
        &patch_path,
        Path::new("--no-color"),
    ]);
    assert_eq!(created.status.code(), Some(0), "{}", stderr(&created));
    let applied = run(&[
        &old,
        Path::new("--apply-patch"),
        &patch_path,
        Path::new("--merge-output"),
        &out,
        Path::new("--no-color"),
    ]);
    assert_eq!(applied.status.code(), Some(0), "{}", stderr(&applied));
    assert_eq!(std::fs::read(out.join("keep.txt")).unwrap(), b"new");
    assert_eq!(std::fs::read(out.join("same.txt")).unwrap(), b"same");
    assert_eq!(std::fs::read(out.join("sub/deep.txt")).unwrap(), b"deep");
    assert!(!out.join("remove.txt").exists());

    let zstd_patch = dir.path().join("official-zstd.hdiff");
    let zstd_out = dir.path().join("zstd-out");
    let status = Command::new(hdiffz)
        .args([
            "-f",
            "-c-zstd",
            old.to_str().unwrap(),
            new.to_str().unwrap(),
            zstd_patch.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "hdiffz failed to create zstd dir patch");
    let applied = run(&[
        &old,
        Path::new("--apply-patch"),
        &zstd_patch,
        Path::new("--merge-output"),
        &zstd_out,
        Path::new("--no-color"),
    ]);
    assert_eq!(applied.status.code(), Some(0), "{}", stderr(&applied));
    assert_eq!(std::fs::read(zstd_out.join("keep.txt")).unwrap(), b"new");
    assert_eq!(std::fs::read(zstd_out.join("same.txt")).unwrap(), b"same");
}

#[test]
fn applies_pure_rust_uncompressed_hdiff() {
    let dir = tempfile::tempdir().unwrap();
    let output_path = dir.path().join("patched.bin");
    let output = run(&[
        &fixture("binary/old.bin"),
        Path::new("--apply-patch"),
        &fixture("hdiff/change.hdiff"),
        Path::new("--merge-output"),
        &output_path,
        Path::new("--no-color"),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stdout(&output).contains("pure Rust"), "{}", stdout(&output));
    assert_eq!(
        std::fs::read(output_path).unwrap(),
        std::fs::read(fixture("binary/new.bin")).unwrap()
    );
}

#[test]
fn applies_pure_rust_zstd_hdiff() {
    let dir = tempfile::tempdir().unwrap();
    let output_path = dir.path().join("patched-large.bin");
    let output = run(&[
        &fixture("hdiff/large-old.bin"),
        Path::new("--apply-patch"),
        &fixture("hdiff/large-zstd.hdiff"),
        Path::new("--merge-output"),
        &output_path,
        Path::new("--no-color"),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stdout(&output).contains("pure Rust"), "{}", stdout(&output));
    assert_eq!(
        std::fs::read(output_path).unwrap(),
        std::fs::read(fixture("hdiff/large-new.bin")).unwrap()
    );
}

#[test]
fn applies_pure_rust_lzma2_hdiff() {
    let dir = tempfile::tempdir().unwrap();
    let output_path = dir.path().join("patched-lzma2.bin");
    let output = run(&[
        &fixture("hdiff/large-old.bin"),
        Path::new("--apply-patch"),
        &fixture("hdiff/large-lzma2.hdiff"),
        Path::new("--merge-output"),
        &output_path,
        Path::new("--no-color"),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stdout(&output).contains("pure Rust"), "{}", stdout(&output));
    assert_eq!(
        std::fs::read(output_path).unwrap(),
        std::fs::read(fixture("hdiff/large-new.bin")).unwrap()
    );
}

#[test]
fn hdiff_patch_compatible_file_and_folder_roundtrip() {
    let (Some(hdiffz), Some(hpatchz)) = (local_tool("hdiffz"), local_tool("hpatchz")) else {
        eprintln!("skipping HDiffPatch test: hdiffz/hpatchz not downloaded");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let file_patch = dir.path().join("file.hdiff");
    let file_out = dir.path().join("new.bin");
    let created = run(&[
        &fixture("binary/old.bin"),
        &fixture("binary/new.bin"),
        Path::new("--patch-format"),
        Path::new("hdiff"),
        Path::new("--hdiffz"),
        &hdiffz,
        Path::new("--patch-output"),
        &file_patch,
        Path::new("--no-color"),
    ]);
    assert_eq!(created.status.code(), Some(0), "{}", stderr(&created));
    let applied = run(&[
        &fixture("binary/old.bin"),
        Path::new("--patch-format"),
        Path::new("hdiff"),
        Path::new("--hpatchz"),
        &hpatchz,
        Path::new("--apply-patch"),
        &file_patch,
        Path::new("--merge-output"),
        &file_out,
        Path::new("--no-color"),
    ]);
    assert_eq!(applied.status.code(), Some(0), "{}", stderr(&applied));
    assert_eq!(
        std::fs::read(&file_out).unwrap(),
        std::fs::read(fixture("binary/new.bin")).unwrap()
    );

    let folder_patch = dir.path().join("folder.hdiff");
    let folder_out = dir.path().join("folder-out");
    let created = run(&[
        &fixture("dir/left"),
        &fixture("dir/right"),
        Path::new("--patch-format"),
        Path::new("hdiff"),
        Path::new("--hdiffz"),
        &hdiffz,
        Path::new("--patch-output"),
        &folder_patch,
        Path::new("--no-color"),
    ]);
    assert_eq!(created.status.code(), Some(0), "{}", stderr(&created));
    let applied = run(&[
        &fixture("dir/left"),
        Path::new("--patch-format"),
        Path::new("hdiff"),
        Path::new("--hpatchz"),
        &hpatchz,
        Path::new("--apply-patch"),
        &folder_patch,
        Path::new("--merge-output"),
        &folder_out,
        Path::new("--no-color"),
    ]);
    assert_eq!(applied.status.code(), Some(0), "{}", stderr(&applied));
    assert!(folder_out.join("new-only.txt").exists());
    assert!(!folder_out.join("old-only.txt").exists());
}

#[test]
fn folder_patch_create_and_apply() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    let output_dir = dir.path().join("applied");
    let patch = dir.path().join("folder.patch");
    for root in [&left, &right] {
        std::fs::create_dir_all(root).unwrap();
    }
    std::fs::create_dir_all(left.join("nested")).unwrap();
    std::fs::create_dir_all(right.join("nested")).unwrap();
    std::fs::write(left.join("same.txt"), "same\n").unwrap();
    std::fs::write(right.join("same.txt"), "same\n").unwrap();
    std::fs::write(left.join("nested/change.txt"), "old\n").unwrap();
    std::fs::write(right.join("nested/change.txt"), "new\n").unwrap();
    std::fs::write(left.join("removed.txt"), "left only\n").unwrap();
    std::fs::write(right.join("added.txt"), "right only\n").unwrap();

    let created = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--patch-output",
        patch.to_str().unwrap(),
        "--no-color",
    ]);
    assert_eq!(created.status.code(), Some(0), "{}", stderr(&created));
    assert!(
        stdout(&created).contains("folder patch created"),
        "{}",
        stdout(&created)
    );

    let applied = run_str(&[
        left.to_str().unwrap(),
        "--apply-patch",
        patch.to_str().unwrap(),
        "--merge-output",
        output_dir.to_str().unwrap(),
        "--no-color",
    ]);
    assert_eq!(applied.status.code(), Some(0), "{}", stderr(&applied));
    assert!(
        stdout(&applied).contains("folder patch applied"),
        "{}",
        stdout(&applied)
    );
    assert_eq!(
        std::fs::read_to_string(output_dir.join("nested/change.txt")).unwrap(),
        "new\n"
    );
    assert_eq!(
        std::fs::read_to_string(output_dir.join("added.txt")).unwrap(),
        "right only\n"
    );
    assert!(!output_dir.join("removed.txt").exists());
    assert!(
        left.join("removed.txt").exists(),
        "source must stay unchanged"
    );
}

#[test]
fn external_tool_delegates_and_propagates_status() {
    let script = "import sys; print('external:'); sys.exit(1)";
    let output = run_str(&[
        fixture("text/old.txt").to_str().unwrap(),
        fixture("text/new.txt").to_str().unwrap(),
        "--external-tool",
        "python",
        "--external-arg",
        "-c",
        "--external-arg",
        script,
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stdout(&output).contains("external:"), "{}", stdout(&output));

    let equal = run_str(&[
        fixture("text/old.txt").to_str().unwrap(),
        fixture("text/old.txt").to_str().unwrap(),
        "--external-tool",
        "python",
        "--external-arg",
        "-c",
        "--external-arg",
        "print('same')",
    ]);
    assert_eq!(equal.status.code(), Some(0), "{}", stderr(&equal));
    assert!(stdout(&equal).contains("same"), "{}", stdout(&equal));

    let failed = run_str(&[
        fixture("text/old.txt").to_str().unwrap(),
        fixture("text/new.txt").to_str().unwrap(),
        "--external-tool",
        "python",
        "--external-arg",
        "-c",
        "--external-arg",
        "import sys; sys.exit(3)",
    ]);
    assert_eq!(failed.status.code(), Some(2), "{}", stderr(&failed));
    assert!(
        stderr(&failed).contains("external tool"),
        "{}",
        stderr(&failed)
    );
}

#[test]
fn binary_patch_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let patch = dir.path().join("change.patch");
    let output = run(&[
        &fixture("binary/old.bin"),
        &fixture("binary/new.bin"),
        Path::new("--patch-output"),
        &patch,
    ]);
    assert_eq!(output.status.code(), Some(0));
    let bytes = std::fs::read(&patch).unwrap();
    assert!(bytes.len() > 20, "patch is unexpectedly small");
    assert!(bytes.iter().any(|byte| *byte != 0), "patch is empty");
}

#[test]
fn alternate_reports_are_well_formed() {
    let markdown = run_str(&[
        fixture("json/old.json").to_str().unwrap(),
        fixture("json/new.json").to_str().unwrap(),
        "--format",
        "markdown",
    ]);
    let text = stdout(&markdown);
    assert!(text.starts_with("# DiffEverything report"));
    assert!(text.contains("JSON changes"));

    let html = run_str(&[
        fixture("dir/left").to_str().unwrap(),
        fixture("dir/right").to_str().unwrap(),
        "--format",
        "html",
    ]);
    let text = stdout(&html);
    assert!(text.starts_with("<!doctype html>"));
    assert!(text.trim_end().ends_with("</html>"));

    let unified = run_str(&[
        fixture("text/old.txt").to_str().unwrap(),
        fixture("text/new.txt").to_str().unwrap(),
        "--format",
        "unified",
        "--detail",
        "full",
    ]);
    let text = stdout(&unified);
    assert!(text.starts_with("--- "));
    assert!(text.contains("+++ "));
    assert!(text.contains("@@ -1,5 +1,7 @@"));
}

#[test]
fn unified_default_keeps_complete_hunks() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.txt");
    let new = dir.path().join("new.txt");
    std::fs::write(&old, "a\nb\nc\nd\ne\nf\n").unwrap();
    std::fs::write(&new, "a\nB\nc\nd\nE\nf\n").unwrap();
    let concise = run_str(&[
        old.to_str().unwrap(),
        new.to_str().unwrap(),
        "--format",
        "unified",
        "--no-color",
    ]);
    let full = run_str(&[
        old.to_str().unwrap(),
        new.to_str().unwrap(),
        "--format",
        "unified",
        "--detail",
        "full",
        "--no-color",
    ]);
    assert_eq!(concise.status.code(), Some(1));
    assert_eq!(
        stdout(&concise),
        stdout(&full),
        "default unified output must keep complete hunks"
    );
    let text = stdout(&concise);
    assert!(text.contains("-b") && text.contains("+B"), "{text}");
    assert!(text.contains("-e") && text.contains("+E"), "{text}");
}

#[test]
fn large_repetitive_text_diff_keeps_quality() {
    let dir = tempfile::tempdir().unwrap();
    let old_path = dir.path().join("old.txt");
    let new_path = dir.path().join("new.txt");
    let variants: Vec<String> = (0..5)
        .map(|index| format!("variant-{index} {}\n", "x".repeat(40)))
        .collect();
    let changed = format!("CHANGED   {}\n", "x".repeat(40));
    let mut left = String::new();
    let mut right = String::new();
    for index in 0..6_000 {
        left.push_str(&variants[index % variants.len()]);
        if index <= 5_900 && index % 100 == 0 {
            right.push_str(&changed);
        } else {
            right.push_str(&variants[index % variants.len()]);
        }
    }
    std::fs::write(&old_path, &left).unwrap();
    std::fs::write(&new_path, &right).unwrap();
    let output = run_str(&[
        old_path.to_str().unwrap(),
        new_path.to_str().unwrap(),
        "--format",
        "json",
        "--detail",
        "full",
        "--context",
        "0",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let body = &report["root"]["body"];
    assert_eq!(body["left_lines"], 6_000, "{body}");
    assert_eq!(body["right_lines"], 6_000, "{body}");
    assert_eq!(body["added_lines"], 60, "{body}");
    assert_eq!(body["removed_lines"], 60, "{body}");
    let hunks = body["hunks"].as_array().unwrap();
    assert_eq!(hunks.len(), 60, "hunks={}", hunks.len());
    assert_eq!(hunks[0]["old_start"], 1);
    assert_eq!(hunks[0]["new_start"], 1);
    let lines = hunks[0]["lines"].as_array().unwrap();
    assert!(
        lines.iter().any(|line| line["tag"] == "delete"
            && line["text"].as_str().unwrap().starts_with("variant-0"))
    );
    assert!(lines.iter().any(
        |line| line["tag"] == "insert" && line["text"].as_str().unwrap().starts_with("CHANGED")
    ));
}

#[test]
fn unified_reports_missing_final_newline() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.txt");
    let new = dir.path().join("new.txt");
    std::fs::write(&old, "a\nb").unwrap();
    std::fs::write(&new, "a\nb\n").unwrap();
    let output = run_str(&[
        old.to_str().unwrap(),
        new.to_str().unwrap(),
        "--format",
        "unified",
        "--detail",
        "full",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("\\ No newline at end of file"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn unified_preserves_crlf_line_endings() {
    let dir = tempfile::tempdir().unwrap();
    let crlf = dir.path().join("crlf.txt");
    let lf = dir.path().join("lf.txt");
    std::fs::write(&crlf, b"a\r\nb\r\n").unwrap();
    std::fs::write(&lf, b"a\nb\n").unwrap();
    let output = run_str(&[
        crlf.to_str().unwrap(),
        lf.to_str().unwrap(),
        "--format",
        "unified",
        "--detail",
        "full",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("-a\r\n"), "{text:?}");
    assert!(text.contains("+a\n"), "{text:?}");
}

#[test]
fn unified_head_selects_changed_lines() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.txt");
    let new = dir.path().join("new.txt");
    let old_text: String = (1..=30).map(|line| format!("line{line}\n")).collect();
    let new_text: String = (1..=30)
        .map(|line| {
            if line == 15 {
                "CHANGED\n".to_string()
            } else {
                format!("line{line}\n")
            }
        })
        .collect();
    std::fs::write(&old, old_text).unwrap();
    std::fs::write(&new, new_text).unwrap();
    let output = run_str(&[
        old.to_str().unwrap(),
        new.to_str().unwrap(),
        "--format",
        "unified",
        "--head",
        "1",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(!text.contains("No differences"), "{text}");
    assert!(text.contains("@@ "), "{text}");
    assert!(
        text.contains("-line15") || text.contains("+CHANGED"),
        "{text}"
    );
}

#[test]
fn name_only_uses_the_requested_format() {
    let old = fixture("text/old.txt");
    let new = fixture("text/new.txt");
    let markdown = run_str(&[
        old.to_str().unwrap(),
        new.to_str().unwrap(),
        "--format",
        "markdown",
        "--name-only",
    ]);
    assert!(
        stdout(&markdown).starts_with("- `~`"),
        "{}",
        stdout(&markdown)
    );

    let html = run_str(&[
        old.to_str().unwrap(),
        new.to_str().unwrap(),
        "--format",
        "html",
        "--name-only",
    ]);
    let text = stdout(&html);
    assert!(text.starts_with("<!doctype html>"), "{text}");
    assert!(text.contains("<ul class=\"changes\">"), "{text}");

    let unified = run_str(&[
        old.to_str().unwrap(),
        new.to_str().unwrap(),
        "--format",
        "unified",
        "--name-only",
    ]);
    assert!(stdout(&unified).starts_with("# ~"), "{}", stdout(&unified));
}

#[test]
fn name_only_json_is_valid_json() {
    let output = run_str(&[
        fixture("text/old.txt").to_str().unwrap(),
        fixture("text/new.txt").to_str().unwrap(),
        "--format",
        "json",
        "--name-only",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let value: Value = serde_json::from_slice(&output.stdout).expect("name-only JSON");
    assert_eq!(value["schema_version"], "2.0");
    assert!(
        value["changed_paths"]
            .as_array()
            .is_some_and(|paths| !paths.is_empty()),
        "{value}"
    );
}

#[test]
fn reordered_csv_columns_are_reported_as_different() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.csv");
    let new = dir.path().join("new.csv");
    std::fs::write(&old, "a,b\n1,2\n").unwrap();
    std::fs::write(&new, "b,a\n2,1\n").unwrap();
    let output = run_str(&[
        old.to_str().unwrap(),
        new.to_str().unwrap(),
        "--format",
        "json",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["status"], "different");
    assert_eq!(
        value["root"]["body"]["columns_moved"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "{value}"
    );
}

#[test]
fn summary_only_is_honored_by_all_formats() {
    let old = fixture("text/old.txt");
    let new = fixture("text/new.txt");
    for (format, forbidden) in [
        ("json", "\"hunks\""),
        ("markdown", "```diff"),
        ("html", "pre class=\"diff\""),
        ("unified", "@@ "),
    ] {
        let output = run_str(&[
            old.to_str().unwrap(),
            new.to_str().unwrap(),
            "--format",
            format,
            "--summary-only",
            "--no-color",
        ]);
        assert_eq!(output.status.code(), Some(1), "{format}");
        let text = stdout(&output);
        assert!(
            !text.contains(forbidden),
            "{format} summary contains detail: {text}"
        );
    }
}

#[test]
fn markdown_report_escapes_untrusted_labels() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.json");
    let new = dir.path().join("new.json");
    std::fs::write(&old, r#"{"<img src=x onerror=alert(1)>":1}"#).unwrap();
    std::fs::write(&new, r#"{"<img src=x onerror=alert(1)>":2}"#).unwrap();
    let output = run_str(&[
        old.to_str().unwrap(),
        new.to_str().unwrap(),
        "--format",
        "markdown",
        "--detail",
        "full",
    ]);
    let text = stdout(&output);
    assert!(text.contains("&lt;img"), "{text}");
    assert!(!text.contains("<img src=x"), "{text}");
}

#[test]
fn identical_trees_truncated_by_depth_exit_three() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    for root in [&left, &right] {
        std::fs::create_dir_all(root.join("d0/d1/d2/d3")).unwrap();
        std::fs::write(root.join("d0/d1/d2/d3/f.txt"), "same\n").unwrap();
    }
    let output = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--max-depth",
        "3",
        "--quiet",
    ]);
    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
}

#[test]
fn missing_key_column_is_warned_about() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.csv");
    let new = dir.path().join("new.csv");
    std::fs::write(&old, "id,name\n1,a\n").unwrap();
    std::fs::write(&new, "id,name\n1,b\n").unwrap();
    let output = run_str(&[
        old.to_str().unwrap(),
        new.to_str().unwrap(),
        "--key",
        "nope",
        "--format",
        "json",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        value["warnings"]
            .as_array()
            .is_some_and(|warnings| warnings.iter().any(|warning| warning
                .as_str()
                .is_some_and(|text| text.contains("key column")))),
        "{value}"
    );
}

#[test]
fn empty_directory_presence_is_compared() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    std::fs::create_dir_all(left.join("only-left")).unwrap();
    std::fs::create_dir_all(right.join("only-right")).unwrap();
    let output = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("only-left"), "{text}");
    assert!(text.contains("only-right"), "{text}");

    std::fs::create_dir_all(right.join("only-left")).unwrap();
    std::fs::remove_dir_all(right.join("only-right")).unwrap();
    let same = run_str(&[left.to_str().unwrap(), right.to_str().unwrap(), "--quiet"]);
    assert_eq!(same.status.code(), Some(0), "{}", stderr(&same));
}

#[test]
fn exclude_directory_name_removes_the_subtree() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    std::fs::create_dir_all(left.join("sub")).unwrap();
    std::fs::create_dir_all(right.join("sub")).unwrap();
    std::fs::write(left.join("sub/y.txt"), "old\n").unwrap();
    std::fs::write(right.join("sub/y.txt"), "new\n").unwrap();
    let output = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--exclude",
        "sub",
        "--quiet",
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
}

#[test]
fn invalid_exclude_glob_is_a_runtime_error() {
    let output = run_str(&[
        fixture("dir/left").to_str().unwrap(),
        fixture("dir/right").to_str().unwrap(),
        "--exclude",
        "[bad",
    ]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("invalid exclude"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn compares_extended_formats_from_cli() {
    let cases = [
        (
            "fixtures/tabular/old.parquet",
            "fixtures/tabular/new.parquet",
            "PARQUET",
        ),
        (
            "fixtures/tabular/old.avro",
            "fixtures/tabular/new.avro",
            "AVRO",
        ),
        (
            "fixtures/tabular/old.orc",
            "fixtures/tabular/new.orc",
            "ORC",
        ),
        (
            "fixtures/serialization/old.cbor",
            "fixtures/serialization/new.cbor",
            "CBOR",
        ),
        (
            "fixtures/serialization/old.msgpack",
            "fixtures/serialization/new.msgpack",
            "MESSAGEPACK",
        ),
        (
            "fixtures/serialization/old.pb",
            "fixtures/serialization/new.pb",
            "PROTOBUF",
        ),
        (
            "fixtures/documents/old.odt",
            "fixtures/documents/new.odt",
            "odt",
        ),
        (
            "fixtures/documents/old.odp",
            "fixtures/documents/new.odp",
            "odp",
        ),
        (
            "fixtures/documents/old.epub",
            "fixtures/documents/new.epub",
            "EPUB",
        ),
        (
            "fixtures/documents/old.rtf",
            "fixtures/documents/new.rtf",
            "RTF",
        ),
        (
            "fixtures/documents/old.eml",
            "fixtures/documents/new.eml",
            "EML",
        ),
        (
            "fixtures/packages/old.squashfs",
            "fixtures/packages/new.squashfs",
            "SQUASHFS",
        ),
        (
            "fixtures/packages/old.snap",
            "fixtures/packages/new.snap",
            "SNAP",
        ),
        (
            "fixtures/packages/old.appimage",
            "fixtures/packages/new.appimage",
            "APPIMAGE",
        ),
        (
            "fixtures/packages/old.flatpak",
            "fixtures/packages/new.flatpak",
            "FLATPAK",
        ),
        (
            "fixtures/packages/old.dmg",
            "fixtures/packages/new.dmg",
            "DMG",
        ),
        (
            "fixtures/packages/old.msix",
            "fixtures/packages/new.msix",
            "MSIX",
        ),
        (
            "fixtures/packages/old.aab",
            "fixtures/packages/new.aab",
            "AAB",
        ),
        (
            "fixtures/packages/old.ext4",
            "fixtures/packages/new.ext4",
            "EXT4",
        ),
        ("fixtures/media/old.mp4", "fixtures/media/new.mp4", "VIDEO"),
    ];
    for (left, right, marker) in cases {
        let left = workspace_path(left);
        let right = workspace_path(right);
        let output = run(&[
            &left,
            &right,
            Path::new("--detail"),
            Path::new("full"),
            Path::new("--no-color"),
        ]);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{marker}: {}",
            stderr(&output)
        );
        let text = stdout(&output);
        assert!(text.contains(marker), "{marker}: {text}");
    }

    let left = workspace_path("fixtures/media/old.wav");
    let right = workspace_path("fixtures/media/new.wav");
    let output = run(&[
        &left,
        &right,
        Path::new("--detail"),
        Path::new("full"),
        Path::new("--no-color"),
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("audio") && text.contains("waveform"),
        "{text}"
    );
}

#[test]
fn progress_is_written_to_stderr_when_forced() {
    let left = workspace_path("fixtures/dir/left");
    let right = workspace_path("fixtures/dir/right");
    let output = run(&[
        &left,
        &right,
        Path::new("--progress"),
        Path::new("--jobs"),
        Path::new("4"),
        Path::new("--no-color"),
        Path::new("--detail"),
        Path::new("full"),
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stdout(&output).contains("directory"), "{}", stdout(&output));
    assert!(
        stderr(&output).contains("Comparing"),
        "progress missing from stderr: {}",
        stderr(&output)
    );
}

#[test]
fn help_is_grouped_and_includes_examples() {
    let output = run_str(&["--help"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("Usage: diff-everything [OPTIONS] [LEFT] [RIGHT]"),
        "{text}"
    );
    let headings = [
        "Comparison:",
        "Output & filtering:",
        "Limits:",
        "Performance & progress:",
        "Media & OCR:",
        "Merge, sync & patches:",
        "Sessions, remote & downloads:",
        "Security:",
        "Decompilation & approvals:",
        "External tools & help:",
    ];
    let mut previous = 0usize;
    for heading in headings {
        let position = text
            .find(heading)
            .unwrap_or_else(|| panic!("missing {heading}\n{text}"));
        assert!(
            position >= previous,
            "{heading} is out of order in help\n{text}"
        );
        previous = position;
    }
    assert!(text.contains("Option groups:"), "{text}");
    assert!(text.contains("--aria2 <FILE>"), "{text}");
    assert!(!text.contains("PDF & OCR:"), "{text}");
    assert!(text.contains("Examples:"), "{text}");
    assert!(text.contains("--style <STYLE>"), "{text}");
    assert!(text.contains("--git-history"), "{text}");
}

#[test]
fn concise_limit_is_applied_during_comparison_and_stays_display_only() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.csv");
    let new = dir.path().join("new.csv");
    let mut old_text = String::from("id,value\n");
    let mut new_text = String::from("id,value\n");
    for index in 0..20 {
        old_text.push_str(&format!("{index},old-{index}\n"));
        new_text.push_str(&format!("{index},new-{index}\n"));
    }
    std::fs::write(&old, old_text).unwrap();
    std::fs::write(&new, new_text).unwrap();

    let output = run_str(&[
        old.to_str().unwrap(),
        new.to_str().unwrap(),
        "--detail",
        "5",
        "--format",
        "json",
        "--no-progress",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["completeness"], "complete", "{report:#}");
    assert_eq!(report["root"]["body"]["truncated"], true, "{report:#}");
    assert_eq!(
        report["root"]["body"]["rows"].as_array().unwrap().len(),
        5,
        "{report:#}"
    );
}

#[test]
fn html_side_by_side_views_for_documents_and_slides() {
    let docx = run_str(&[
        fixture("docs/old.docx").to_str().unwrap(),
        fixture("docs/new.docx").to_str().unwrap(),
        "--format",
        "html",
        "--no-progress",
    ]);
    assert_eq!(docx.status.code(), Some(1), "{}", stderr(&docx));
    assert!(stdout(&docx).contains("Side-by-side"), "{}", stdout(&docx));

    let pptx = run_str(&[
        fixture("docs/old.pptx").to_str().unwrap(),
        fixture("docs/new.pptx").to_str().unwrap(),
        "--format",
        "html",
        "--no-progress",
    ]);
    assert_eq!(pptx.status.code(), Some(1), "{}", stderr(&pptx));
    assert!(
        stdout(&pptx).contains("Slide side-by-side"),
        "{}",
        stdout(&pptx)
    );
}

#[test]
fn version_reports_codename_and_build_info() {
    let long = run_str(&["--version"]);
    assert_eq!(long.status.code(), Some(0), "{}", stderr(&long));
    let text = stdout(&long);
    for field in [
        "2.0.3 (Cyprus)",
        "Commit:",
        "Build:",
        "Built:",
        "UTC",
        "Rust:",
        "License:",
        "Repository:",
    ] {
        assert!(text.contains(field), "missing {field}\n{text}");
    }
    assert!(!text.contains("Features:"), "{text}");
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.len() >= 8, "{text}");
    assert!(lines[0].starts_with("+="), "{text}");
    assert!(lines.last().unwrap().starts_with("+="), "{text}");
    let width = lines[0].chars().count();
    assert!(
        lines.iter().all(|line| line.chars().count() == width),
        "version card lines should align without color:\n{text}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("|   Commit:     ")),
        "{text}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("|   Build:      ")),
        "{text}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("|   Built:      ")),
        "{text}"
    );
    assert!(
        !text.contains('\x1b'),
        "piped version output should not use ANSI: {text}"
    );

    let short = run_str(&["-V"]);
    assert_eq!(short.status.code(), Some(0), "{}", stderr(&short));
    let text = stdout(&short);
    assert!(
        text.trim()
            .starts_with("diff-everything 2.0.3 (Cyprus) built "),
        "{text}"
    );
    assert!(text.trim().ends_with(" UTC"), "{text}");
}

#[test]
fn support_lists_formats_and_details() {
    let all = run_str(&["--support"]);
    assert_eq!(all.status.code(), Some(0), "{}", stderr(&all));
    let text = stdout(&all);
    for expected in ["Supported formats", "json", "archive", "git-history"] {
        assert!(text.contains(expected), "missing {expected}\n{text}");
    }

    let detail = run_str(&["--support", "json"]);
    assert_eq!(detail.status.code(), Some(0), "{}", stderr(&detail));
    let detail_text = stdout(&detail);
    assert!(
        detail_text.contains("JSON [Structured data]"),
        "{detail_text}"
    );
    assert!(detail_text.contains("Semantic path-level"), "{detail_text}");
    assert!(detail_text.contains("Cross-format"), "{detail_text}");

    let alias = run_str(&["--support", "parquet"]);
    assert_eq!(alias.status.code(), Some(0), "{}", stderr(&alias));
    assert!(stdout(&alias).contains("PARQUET"), "{}", stdout(&alias));

    let unknown = run_str(&["--support", "nonsense"]);
    assert_eq!(unknown.status.code(), Some(2), "{}", stderr(&unknown));
    assert!(
        stderr(&unknown).contains("unknown format"),
        "{}",
        stderr(&unknown)
    );
}

#[test]
fn support_catalog_lists_categories_and_searches() {
    let categories = run_str(&["--support", "categories"]);
    assert_eq!(categories.status.code(), Some(0), "{}", stderr(&categories));
    let categories_text = stdout(&categories);
    for expected in [
        "Supported categories",
        "Text and code",
        "Structured data",
        "Inputs",
    ] {
        assert!(
            categories_text.contains(expected),
            "missing {expected}\n{categories_text}"
        );
    }

    let category = run_str(&["--support", "category:images"]);
    assert_eq!(category.status.code(), Some(0), "{}", stderr(&category));
    let category_text = stdout(&category);
    assert!(
        category_text.contains("Images and media ("),
        "{category_text}"
    );
    assert!(category_text.contains("ico"), "{category_text}");

    let list = run_str(&["--support", "list"]);
    assert_eq!(list.status.code(), Some(0), "{}", stderr(&list));
    assert!(
        stdout(&list).contains("Supported formats"),
        "{}",
        stdout(&list)
    );

    let search = run_str(&["--support", "search:parquet"]);
    assert_eq!(search.status.code(), Some(0), "{}", stderr(&search));
    let search_text = stdout(&search);
    assert!(
        search_text.contains("Search results for `parquet`"),
        "{search_text}"
    );
    assert!(
        search_text.contains("PARQUET [Serialized data]"),
        "{search_text}"
    );
    assert!(search_text.contains("matched:"), "{search_text}");

    let alias = run_str(&["--support", "yml"]);
    assert_eq!(alias.status.code(), Some(0), "{}", stderr(&alias));
    assert!(
        stdout(&alias).contains("YAML [Structured data]"),
        "{}",
        stdout(&alias)
    );

    let unknown_category = run_str(&["--support", "category:nope"]);
    assert_eq!(
        unknown_category.status.code(),
        Some(2),
        "{}",
        stderr(&unknown_category)
    );
    assert!(
        stderr(&unknown_category).contains("unknown category"),
        "{}",
        stderr(&unknown_category)
    );

    let no_match = run_str(&["--support", "search:zzzz-no-such-format"]);
    assert_eq!(no_match.status.code(), Some(2), "{}", stderr(&no_match));
    assert!(
        stderr(&no_match).contains("no formats matched"),
        "{}",
        stderr(&no_match)
    );
}

#[test]
fn truncation_reasons_are_specific_across_output_formats() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    for index in 0..3 {
        std::fs::write(
            left.join(format!("f{index}.txt")),
            format!("same {index}\n"),
        )
        .unwrap();
        std::fs::write(
            right.join(format!("f{index}.txt")),
            format!("same {index}\n"),
        )
        .unwrap();
    }

    let entry_notice = "part of the input was skipped by limits: entry limit;";
    let bin_ansi = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--max-entries",
        "1",
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(bin_ansi.status.code(), Some(3), "{}", stderr(&bin_ansi));
    assert!(
        stdout(&bin_ansi).contains(entry_notice),
        "{}",
        stdout(&bin_ansi)
    );
    assert!(
        stdout(&bin_ansi).contains("directory entry limit"),
        "{}",
        stdout(&bin_ansi)
    );
    for format in ["markdown", "html", "unified"] {
        let output = run_str(&[
            left.to_str().unwrap(),
            right.to_str().unwrap(),
            "--max-entries",
            "1",
            "--format",
            format,
            "--no-color",
            "--no-progress",
        ]);
        assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
        let text = stdout(&output);
        assert!(
            text.contains("part of the input was skipped by limits: entry limit;"),
            "{format}: {text}"
        );
        assert!(text.contains("directory entry limit"), "{format}: {text}");
    }

    let table_left = dir.path().join("left.csv");
    let table_right = dir.path().join("right.csv");
    std::fs::write(&table_left, "id,name\n1,Alice\n2,Bob\n3,Carol\n").unwrap();
    std::fs::write(&table_right, "id,name\n1,Alicia\n2,Robert\n3,Caroline\n").unwrap();
    let table_reason = "table changed rows capped (--max-table-rows)";
    for format in ["ansi", "markdown", "html", "unified"] {
        let mut args = vec![
            table_left.to_str().unwrap(),
            table_right.to_str().unwrap(),
            "--detail",
            "full",
            "--max-table-rows",
            "1",
            "--no-color",
            "--no-progress",
        ];
        if format != "ansi" {
            args.extend(["--format", format]);
        }
        let output = run_str(&args);
        assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
        let text = stdout(&output);
        if format == "unified" {
            assert!(
                text.contains("# detail truncated: all input was compared"),
                "{format}: {text}"
            );
        } else {
            assert!(text.contains("DETAIL TRUNCATED"), "{format}: {text}");
        }
        assert!(text.contains(table_reason), "{format}: {text}");
        assert!(
            !text.contains("part of the input was skipped by limits"),
            "{format}: {text}"
        );
    }

    let big_left = dir.path().join("old.bin");
    let big_right = dir.path().join("new.bin");
    std::fs::write(&big_left, "alpha\nbeta\n").unwrap();
    std::fs::write(&big_right, "alphax\nbetax\n").unwrap();
    let summary_reason = "summary only (detail truncated by --max-file-bytes detailed-diff limit)";
    for format in ["ansi", "markdown", "html", "unified"] {
        let mut args = vec![
            big_left.to_str().unwrap(),
            big_right.to_str().unwrap(),
            "--max-file-bytes",
            "4",
            "--no-color",
            "--no-progress",
        ];
        if format != "ansi" {
            args.extend(["--format", format]);
        }
        let output = run_str(&args);
        assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
        let text = stdout(&output);
        assert!(text.contains(summary_reason), "{format}: {text}");
        assert!(
            !text.contains("part of the input was skipped by limits"),
            "{format}: {text}"
        );
    }
}

#[test]
fn rich_style_adds_banner_rules_and_line_numbers() {
    let old = fixture("text/old.txt");
    let new = fixture("text/new.txt");
    let rich = run_str(&[
        old.to_str().unwrap(),
        new.to_str().unwrap(),
        "--style",
        "rich",
        "--no-color",
        "--detail",
        "full",
    ]);
    assert_eq!(rich.status.code(), Some(1), "{}", stderr(&rich));
    let text = stdout(&rich);
    assert!(text.starts_with("DiffEverything "), "{text}");
    assert!(text.contains("===="), "{text}");
    assert!(text.contains("-- Changes "), "{text}");
    assert!(text.contains("status   [DIFFERENT]"), "{text}");
    assert!(text.contains(" | "), "{text}");
    assert!(
        text.lines().any(|line| line.contains(" | -")),
        "line-number gutter missing: {text}"
    );

    let auto = run_str(&[
        old.to_str().unwrap(),
        new.to_str().unwrap(),
        "--no-color",
        "--detail",
        "full",
    ]);
    let auto_text = stdout(&auto);
    assert!(!auto_text.contains("===="), "{auto_text}");
    assert!(auto_text.starts_with("DiffEverything "), "{auto_text}");
}

#[test]
fn entry_limits_can_be_removed_for_directories_and_archives() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    for index in 0..3 {
        std::fs::write(
            left.join(format!("file{index}.txt")),
            format!("left{index}\n"),
        )
        .unwrap();
        std::fs::write(
            right.join(format!("file{index}.txt")),
            format!("right{index}\n"),
        )
        .unwrap();
    }

    let capped = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--max-entries",
        "1",
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(capped.status.code(), Some(1), "{}", stderr(&capped));
    let capped_text = stdout(&capped);
    assert!(
        capped_text.contains("directory entry limit"),
        "{capped_text}"
    );
    assert!(!capped_text.contains("file2.txt"), "{capped_text}");

    let unlimited = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--no-entry-limit",
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(unlimited.status.code(), Some(1), "{}", stderr(&unlimited));
    assert!(
        stdout(&unlimited).contains("file2.txt"),
        "{}",
        stdout(&unlimited)
    );
    assert!(
        stderr(&unlimited).contains("entry limit disabled"),
        "{}",
        stderr(&unlimited)
    );

    let left_zip = dir.path().join("left.zip");
    let right_zip = dir.path().join("right.zip");
    std::fs::write(
        &left_zip,
        zip_bytes(&[
            ("a.txt", b"left-a"),
            ("b.txt", b"left-b"),
            ("c.txt", b"left-c"),
        ]),
    )
    .unwrap();
    std::fs::write(
        &right_zip,
        zip_bytes(&[
            ("a.txt", b"right-a"),
            ("b.txt", b"right-b"),
            ("c.txt", b"right-c"),
        ]),
    )
    .unwrap();

    let capped_zip = run_str(&[
        left_zip.to_str().unwrap(),
        right_zip.to_str().unwrap(),
        "--max-entries",
        "1",
        "--no-color",
        "--no-progress",
    ]);
    let capped_zip_text = stdout(&capped_zip);
    assert!(
        capped_zip_text.contains("only the first 1 were read"),
        "{capped_zip_text}"
    );
    assert!(!capped_zip_text.contains("c.txt"), "{capped_zip_text}");

    let unlimited_zip = run_str(&[
        left_zip.to_str().unwrap(),
        right_zip.to_str().unwrap(),
        "--no-limits",
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(
        unlimited_zip.status.code(),
        Some(1),
        "{}",
        stderr(&unlimited_zip)
    );
    let unlimited_zip_text = stdout(&unlimited_zip);
    assert!(unlimited_zip_text.contains("c.txt"), "{unlimited_zip_text}");
    assert!(
        unlimited_zip_text.contains("archive: 3 entries"),
        "{unlimited_zip_text}"
    );
    assert!(
        stderr(&unlimited_zip).contains("all analysis limits disabled"),
        "{}",
        stderr(&unlimited_zip)
    );

    let conflict = run_str(&[
        left_zip.to_str().unwrap(),
        right_zip.to_str().unwrap(),
        "--no-limits",
        "--max-entries",
        "1",
    ]);
    assert_eq!(conflict.status.code(), Some(2), "{}", stderr(&conflict));
    assert!(
        stderr(&conflict).contains("cannot be used with"),
        "{}",
        stderr(&conflict)
    );
}

#[test]
fn exact_entry_limit_is_not_reported_as_truncated() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    for root in [&left, &right] {
        std::fs::create_dir_all(root).unwrap();
        for index in 0..2 {
            std::fs::write(root.join(format!("file{index}.txt")), "same\n").unwrap();
        }
    }

    let output = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--max-entries",
        "2",
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(!text.contains("directory entry limit"), "{text}");
    assert!(!text.contains("TRUNCATED"), "{text}");
}

#[test]
fn packed_executables_require_legal_confirmation() {
    let source = std::fs::read(fixture("executable/diffoscope-test1.exe")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("packed-left.exe");
    let right = dir.path().join("packed-right.exe");
    let packed = pe_with_section_name(&source, b"UPX0\0\0\0\0");
    std::fs::write(&left, &packed).unwrap();
    std::fs::write(&right, &packed).unwrap();

    let blocked = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--no-progress",
    ]);
    assert_eq!(blocked.status.code(), Some(2), "{}", stderr(&blocked));
    assert!(
        stderr(&blocked).contains("packed/protected application detected"),
        "{}",
        stderr(&blocked)
    );
    assert!(
        stderr(&blocked).contains("rerun with -y"),
        "{}",
        stderr(&blocked)
    );

    let allowed = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "-y",
        "--no-color",
        "--no-progress",
    ]);
    assert_ne!(allowed.status.code(), Some(2), "{}", stderr(&allowed));
    assert!(
        stderr(&allowed).contains("packed/protected application detected"),
        "{}",
        stderr(&allowed)
    );
}

#[test]
fn completely_different_is_reported_above_99_percent() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.txt");
    let right = dir.path().join("right.txt");
    let near = dir.path().join("near.txt");
    std::fs::write(&left, format!("{}\n", "a".repeat(1000))).unwrap();
    std::fs::write(&right, format!("{}\n", "b".repeat(1000))).unwrap();
    std::fs::write(&near, format!("{}{}\n", "a".repeat(950), "b".repeat(50))).unwrap();

    let output = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--format",
        "json",
        "--no-progress",
    ]);
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["completely_different"], true);
    assert_eq!(value["status"], "different");
    assert_eq!(value["verdict"], "completely_different");
    assert!(
        value["difference_ratio"].as_f64().unwrap() > 0.99,
        "{value}"
    );

    let ansi = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--no-color",
        "--no-progress",
    ]);
    assert!(
        stdout(&ansi).contains("verdict: COMPLETELY DIFFERENT"),
        "{}",
        stdout(&ansi)
    );

    let near_output = run_str(&[
        left.to_str().unwrap(),
        near.to_str().unwrap(),
        "--format",
        "json",
        "--no-progress",
    ]);
    let near_value: Value = serde_json::from_slice(&near_output.stdout).unwrap();
    assert_eq!(near_value["completely_different"], false);
}

#[test]
fn container_verdict_does_not_equate_any_entry_change_with_total_change() {
    for (left, right) in [
        ("zip/old.zip", "zip/new.zip"),
        ("dir/left", "dir/right"),
        ("apk/old.apk", "apk/new.apk"),
    ] {
        let output = run_str(&[
            fixture(left).to_str().unwrap(),
            fixture(right).to_str().unwrap(),
            "--format",
            "json",
            "--no-progress",
        ]);
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["status"], "different", "{left} vs {right}");
        assert_eq!(
            value["completely_different"], false,
            "small semantic changes must not produce a total-change verdict: {left} vs {right}"
        );

        let ansi = run_str(&[
            fixture(left).to_str().unwrap(),
            fixture(right).to_str().unwrap(),
            "--no-color",
            "--no-progress",
        ]);
        assert!(
            !stdout(&ansi).contains("COMPLETELY DIFFERENT"),
            "{left} vs {right}: {}",
            stdout(&ansi)
        );
    }
}

#[test]
fn verdict_flag_reports_container_difference_ratio() {
    let output = run_str(&[
        fixture("zip/old.zip").to_str().unwrap(),
        fixture("zip/new.zip").to_str().unwrap(),
        "--format",
        "json",
        "--verd",
    ]);
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let ratio = value["difference_ratio"].as_f64().unwrap();
    assert!((0.5..0.9).contains(&ratio), "{value}");
    assert_eq!(value["verdict"], "mostly_different", "{value}");

    let ansi = run_str(&[
        fixture("zip/old.zip").to_str().unwrap(),
        fixture("zip/new.zip").to_str().unwrap(),
        "--no-color",
        "--verd",
    ]);
    let text = stdout(&ansi);
    assert!(text.contains("verdict: MOSTLY DIFFERENT"), "{text}");
    assert!(text.contains("% changed"), "{text}");
}

#[test]
fn no_file_size_limit_disables_detailed_diff_limit() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.txt");
    let right = dir.path().join("right.txt");
    std::fs::write(&left, format!("alpha\n{}\n", "x".repeat(100))).unwrap();
    std::fs::write(&right, format!("beta\n{}\n", "y".repeat(100))).unwrap();

    let limited = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--max-file-bytes",
        "1",
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(limited.status.code(), Some(1), "{}", stderr(&limited));
    let limited_text = stdout(&limited);
    assert!(limited_text.contains("detail truncated"), "{limited_text}");
    assert!(
        limited_text.contains("detailed-diff limit"),
        "{limited_text}"
    );
    assert!(!limited_text.contains("@@ "), "{limited_text}");

    let unlimited = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--no-file-size-limit",
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(unlimited.status.code(), Some(1), "{}", stderr(&unlimited));
    assert!(stdout(&unlimited).contains("@@ "), "{}", stdout(&unlimited));
    assert!(
        stderr(&unlimited).contains("per-file size limit disabled"),
        "{}",
        stderr(&unlimited)
    );

    let conflict = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--no-file-size-limit",
        "--max-file-bytes",
        "1024",
    ]);
    assert_eq!(conflict.status.code(), Some(2), "{}", stderr(&conflict));
    assert!(
        stderr(&conflict).contains("cannot be used with"),
        "{}",
        stderr(&conflict)
    );
}

#[test]
fn ansi_output_sanitizes_control_characters() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.txt");
    let right = dir.path().join("right.txt");
    std::fs::write(&left, "safe\n").unwrap();
    std::fs::write(&right, "safe\x1b[31mINJECTED\x1b[0m\n").unwrap();
    let output = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--no-color",
        "--no-progress",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(!text.contains('\x1b'), "raw escape sequence: {text:?}");
    assert!(text.contains("safe?[31mINJECTED?[0m"), "{text}");
}

#[test]
fn security_scan_blocks_detected_files_with_mock_kaspersky() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.com");
    let right = dir.path().join("right.com");
    std::fs::write(&left, b"left sample").unwrap();
    std::fs::write(&right, b"right sample").unwrap();

    let scanner = write_mock_kaspersky_scanner(dir.path(), "Detected: Mock.Threat C:\\sample.bin");

    let output = run(&[
        &left,
        &right,
        Path::new("--security-scan"),
        Path::new("--kaspersky"),
        &scanner,
        Path::new("--no-progress"),
        Path::new("--no-color"),
    ]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("Kaspersky detected"),
        "{}",
        stderr(&output)
    );
}

#[cfg(feature = "linked-input")]
#[test]
fn linked_download_over_100_mib_requires_yes() {
    use tiny_http::{Method, Response, Server, StatusCode};

    let server = Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            if request.method() == &Method::Head {
                let response = Response::new(
                    StatusCode(200),
                    Vec::new(),
                    std::io::empty(),
                    Some(101 * 1024 * 1024),
                    None,
                )
                .with_chunked_threshold(usize::MAX);
                let _ = request.respond(response);
            } else {
                let _ = request.respond(Response::from_string("small"));
            }
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("local.txt");
    std::fs::write(&local, "local").unwrap();
    let url = format!("http://127.0.0.1:{port}/big.bin");
    let output = run_str(&[
        url.as_str(),
        local.to_str().unwrap(),
        "--no-security-scan",
        "--no-progress",
    ]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let error = stderr(&output);
    assert!(error.contains("100 MiB"), "{error}");
    assert!(error.contains("rerun with -y"), "{error}");
}

#[cfg(feature = "linked-input")]
#[test]
fn linked_inputs_scan_with_kaspersky_by_default() {
    use tiny_http::{Response, Server};

    let server = Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let text_dir = workspace_path("fixtures/text");
    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let name = request.url().trim_start_matches('/');
            match std::fs::read(text_dir.join(name)) {
                Ok(bytes) => {
                    let _ = request.respond(Response::from_data(bytes));
                }
                Err(_) => {
                    let _ = request.respond(Response::empty(404));
                }
            }
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let scanner = mock_kaspersky(dir.path(), "No threats detected.");
    let old = format!("http://127.0.0.1:{port}/old.txt");
    let new = format!("http://127.0.0.1:{port}/new.txt");
    let output = run_str(&[
        old.as_str(),
        new.as_str(),
        "--kaspersky",
        scanner.to_str().unwrap(),
        "--no-progress",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let error = stderr(&output);
    assert!(
        error.contains("scanning linked inputs by default"),
        "{error}"
    );
    assert!(error.contains("no threats detected"), "{error}");

    let skipped = run_str(&[
        old.as_str(),
        new.as_str(),
        "--kaspersky",
        scanner.to_str().unwrap(),
        "--no-security-scan",
        "--no-progress",
        "--no-color",
    ]);
    assert_eq!(skipped.status.code(), Some(1), "{}", stderr(&skipped));
    assert!(
        !stderr(&skipped).contains("Kaspersky"),
        "{}",
        stderr(&skipped)
    );
}

#[test]
fn git_history_compares_commits_with_concise_and_full_detail() {
    if !git_available() {
        return;
    }
    let (_root, left, right) = git_history_pair();
    let concise = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--git-history",
        "--detail",
        "4",
        "--format",
        "json",
        "--no-progress",
    ]);
    assert_eq!(concise.status.code(), Some(1), "{}", stderr(&concise));
    let concise: Value = serde_json::from_slice(&concise.stdout).unwrap();
    assert_eq!(concise["root"]["body"]["format"], "git-history");
    assert_eq!(concise["root"]["body"]["truncated"], true);
    let concise_changes = concise["root"]["body"]["changes"].as_array().unwrap().len();
    assert_eq!(concise_changes, 4, "{concise:#}");

    let full = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--git-history",
        "--detail",
        "full",
        "--format",
        "json",
        "--no-progress",
    ]);
    assert_eq!(full.status.code(), Some(1), "{}", stderr(&full));
    let full: Value = serde_json::from_slice(&full.stdout).unwrap();
    let full_changes = full["root"]["body"]["changes"].as_array().unwrap().len();
    assert!(full_changes > concise_changes, "{full:#}");
    assert_eq!(full["root"]["body"]["truncated"], false);
    assert!(
        full["summary"]["structured_changes"].as_u64().unwrap() > 4,
        "{full:#}"
    );
}

#[test]
fn git_history_clones_url_inputs() {
    if !git_available() {
        return;
    }
    let (root, left, right) = git_history_pair();
    let left_bare = root.path().join("left.git");
    let right_bare = root.path().join("right.git");
    run_git(&[
        "clone",
        "--bare",
        "-q",
        left.to_str().unwrap(),
        left_bare.to_str().unwrap(),
    ]);
    run_git(&[
        "clone",
        "--bare",
        "-q",
        right.to_str().unwrap(),
        right_bare.to_str().unwrap(),
    ]);
    let left = url::Url::from_file_path(&left_bare).unwrap().to_string();
    let right = url::Url::from_file_path(&right_bare).unwrap().to_string();
    let output = run_str(&[
        left.as_str(),
        right.as_str(),
        "--format",
        "json",
        "--no-progress",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["left"]["kind"], "git_history");
    assert_eq!(value["right"]["kind"], "git_history");
    let label = value["root"]["label"].as_str().unwrap();
    assert!(label.contains("2 -> 7 commit(s)"), "{label}");
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn run_git(args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .status()
        .expect("failed to run git");
    assert!(status.success(), "git {args:?} failed");
}

fn git_history_pair() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let left = root.path().join("left");
    let right = root.path().join("right");
    let left_text = left.to_str().unwrap();
    let right_text = right.to_str().unwrap();
    run_git(&["init", "-q", "-b", "main", left_text]);
    run_git(&["-C", left_text, "config", "user.email", "test@example.com"]);
    run_git(&["-C", left_text, "config", "user.name", "Tester"]);
    std::fs::write(left.join("base.txt"), "base").unwrap();
    run_git(&["-C", left_text, "add", "."]);
    run_git(&["-C", left_text, "commit", "-q", "-m", "base commit"]);
    std::fs::write(left.join("left.txt"), "left").unwrap();
    run_git(&["-C", left_text, "add", "."]);
    run_git(&["-C", left_text, "commit", "-q", "-m", "left only commit"]);
    run_git(&["clone", "-q", left_text, right_text]);
    run_git(&["-C", right_text, "config", "user.email", "test@example.com"]);
    run_git(&["-C", right_text, "config", "user.name", "Tester"]);
    for index in 1..=5 {
        std::fs::write(
            right.join(format!("right-{index}.txt")),
            format!("right {index}"),
        )
        .unwrap();
        let message = format!("right commit {index}");
        run_git(&["-C", right_text, "add", "."]);
        run_git(&["-C", right_text, "commit", "-q", "-m", &message]);
    }
    (root, left, right)
}

#[cfg(feature = "linked-input")]
fn mock_kaspersky(dir: &Path, report: &str) -> PathBuf {
    write_mock_kaspersky_scanner(dir, report)
}

/// Build the mock Kaspersky scanner from short runtime fragments rather than
/// embedding a contiguous batch/shell script in the test executable; some AV
/// heuristics otherwise flag the compiled test binary as an embedded script.
fn write_mock_kaspersky_scanner(dir: &Path, report: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let scanner = dir.join("mock-avp.cmd");
        let mut script = String::new();
        script.push_str(&["@echo", "off"].join(" "));
        script.push_str("\r\n");
        script.push_str(&["set", "\"REPORT=%~2\""].join(" "));
        script.push_str("\r\n");
        script.push_str(&["set", "\"REPORT=%REPORT:/R:=%\""].join(" "));
        script.push_str("\r\n");
        script.push_str(&["echo", report, ">\"%REPORT%\""].join(" "));
        script.push_str("\r\n");
        script.push_str(&["exit", "/b", "0"].join(" "));
        script.push_str("\r\n");
        std::fs::write(&scanner, script).unwrap();
        scanner
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let scanner = dir.join("mock-avp.sh");
        let escaped = report.replace('\'', "'\\''");
        let mut script = String::from("#!/bin/sh\n");
        script.push_str("report=\"${2#/R:}\"\n");
        script.push_str(&format!("printf '%s\\n' '{escaped}' > \"$report\"\n"));
        std::fs::write(&scanner, script).unwrap();
        let mut permissions = std::fs::metadata(&scanner).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&scanner, permissions).unwrap();
        scanner
    }
}

fn workspace_path(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join(relative)
}

fn local_tool(name: &str) -> Option<PathBuf> {
    let mut workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    workspace.pop();
    workspace.pop();
    for relative in [
        "testdata/external/tesseract",
        "testdata/external/poppler",
        "testdata/external/hdiffpatch",
        "testdata/tesseract",
        "testdata/poppler",
    ] {
        let root = workspace.join(relative);
        if !root.exists() {
            continue;
        }
        for entry in walkdir::WalkDir::new(&root)
            .max_depth(7)
            .into_iter()
            .flatten()
        {
            if entry.file_type().is_file() {
                let file_name = entry.file_name().to_string_lossy();
                if file_name == name || file_name == format!("{name}.exe") {
                    return Some(entry.path().to_path_buf());
                }
            }
        }
    }
    None
}

#[cfg(feature = "lang-rust")]
#[test]
fn tree_mode_finds_modified_node() {
    let output = run_str(&[
        fixture("code/old.rs").to_str().unwrap(),
        fixture("code/new.rs").to_str().unwrap(),
        "--mode",
        "tree",
        "--ignore-comments",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let text = stdout(&output);
    assert!(text.contains("rust tree: +0 -0 ~1"), "{text}");
    assert!(text.contains("let_declaration"), "{text}");
}

#[test]
fn folder_sync_plan_and_apply() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(left.join("a.txt"), "new a").unwrap();
    std::fs::write(left.join("new.txt"), "new").unwrap();
    std::fs::write(right.join("a.txt"), "old a").unwrap();
    std::fs::write(right.join("extra.txt"), "extra").unwrap();

    let plan = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--sync",
        "mirror-left-to-right",
    ]);
    assert_eq!(plan.status.code(), Some(1));
    let text = stdout(&plan);
    assert!(text.contains("COPY   a.txt"));
    assert!(text.contains("DELETE extra.txt"));

    let applied = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--sync",
        "mirror-left-to-right",
        "--sync-apply",
        "--backup-dir",
        dir.path().join("backup").to_str().unwrap(),
    ]);
    assert_eq!(applied.status.code(), Some(0), "{}", stderr(&applied));
    assert_eq!(
        std::fs::read_to_string(right.join("a.txt")).unwrap(),
        "new a"
    );
    assert!(right.join("new.txt").exists());
    assert!(!right.join("extra.txt").exists());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("backup/extra.txt")).unwrap(),
        "extra"
    );
}

#[test]
fn sync_apply_requires_sync_mode() {
    let output = run_str(&[
        fixture("dir/left").to_str().unwrap(),
        fixture("dir/right").to_str().unwrap(),
        "--sync-apply",
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("--sync-apply requires --sync"));
}

#[test]
fn notebook_cell_merge() {
    use serde_json::json;

    fn notebook(cells: Value) -> Value {
        json!({
            "cells": cells,
            "metadata": {},
            "nbformat": 4,
            "nbformat_minor": 5
        })
    }

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.ipynb");
    let ours = dir.path().join("ours.ipynb");
    let theirs = dir.path().join("theirs.ipynb");
    let conflict = dir.path().join("conflict.ipynb");

    std::fs::write(
        &base,
        serde_json::to_vec_pretty(&notebook(json!([
            {"id":"a","cell_type":"markdown","metadata":{},"source":["# Base\n"]},
            {"id":"b","cell_type":"code","metadata":{},"execution_count":null,"outputs":[],"source":["x = 1\n"]}
        ])))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        &ours,
        serde_json::to_vec_pretty(&notebook(json!([
            {"id":"a","cell_type":"markdown","metadata":{},"source":["# Ours\n"]},
            {"id":"b","cell_type":"code","metadata":{},"execution_count":null,"outputs":[],"source":["x = 1\n"]}
        ])))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        &theirs,
        serde_json::to_vec_pretty(&notebook(json!([
            {"id":"a","cell_type":"markdown","metadata":{},"source":["# Base\n"]},
            {"id":"b","cell_type":"code","metadata":{},"execution_count":null,"outputs":[],"source":["x = 2\n"]}
        ])))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        &conflict,
        serde_json::to_vec_pretty(&notebook(json!([
            {"id":"a","cell_type":"markdown","metadata":{},"source":["# Theirs\n"]},
            {"id":"b","cell_type":"code","metadata":{},"execution_count":null,"outputs":[],"source":["x = 1\n"]}
        ])))
        .unwrap(),
    )
    .unwrap();

    let clean = run_str(&[
        ours.to_str().unwrap(),
        theirs.to_str().unwrap(),
        "--base",
        base.to_str().unwrap(),
    ]);
    assert_eq!(clean.status.code(), Some(0), "{}", stderr(&clean));
    let merged: Value = serde_json::from_slice(&clean.stdout).unwrap();
    let cells = merged["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 2);
    assert!(cells[0]["source"].to_string().contains("Ours"));
    assert!(cells[1]["source"].to_string().contains("x = 2"));

    let conflicted = run_str(&[
        ours.to_str().unwrap(),
        conflict.to_str().unwrap(),
        "--base",
        base.to_str().unwrap(),
    ]);
    assert_eq!(conflicted.status.code(), Some(1));
    let text = stdout(&conflicted);
    assert!(text.contains("<<<<<<< ours"), "{text}");
    assert!(text.contains(">>>>>>> theirs"), "{text}");
}

#[test]
fn session_save_and_load() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("session.json");
    let save = run_str(&[
        fixture("json/old.json").to_str().unwrap(),
        fixture("json/new.json").to_str().unwrap(),
        "--save-session",
        session.to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(save.status.code(), Some(1), "{}", stderr(&save));
    let session_value: Value = serde_json::from_slice(&std::fs::read(&session).unwrap()).unwrap();
    assert_eq!(session_value["version"], 1);
    assert!(session_value["left"].as_str().unwrap().contains("old.json"));

    let load = run_str(&[
        "--load-session",
        session.to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(load.status.code(), Some(1), "{}", stderr(&load));
    let report: Value = serde_json::from_slice(&load.stdout).unwrap();
    assert_eq!(report["status"], "different");
    assert_eq!(report["summary"]["structured_changes"], 5);

    let ambiguous = run_str(&[
        fixture("json/old.json").to_str().unwrap(),
        fixture("json/new.json").to_str().unwrap(),
        "--load-session",
        session.to_str().unwrap(),
    ]);
    assert_eq!(ambiguous.status.code(), Some(2));
    assert!(stderr(&ambiguous).contains("do not pass LEFT/RIGHT"));
}

#[test]
fn ocr_images_when_tesseract_is_available() {
    if local_tool("tesseract").is_none() {
        eprintln!("skipping OCR test: tesseract not downloaded");
        return;
    }
    let tesseract = local_tool("tesseract").unwrap();
    let tessdata = workspace_path("testdata/external/tesseract/tessdata");
    let output = run_str(&[
        fixture("ocr/old.png").to_str().unwrap(),
        fixture("ocr/new.png").to_str().unwrap(),
        "--ocr",
        "--tesseract",
        tesseract.to_str().unwrap(),
        "--tessdata",
        tessdata.to_str().unwrap(),
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("ocr:"), "{text}");
    assert!(text.contains("Hello world"), "{text}");
    assert!(text.contains("Hello OCR"), "{text}");
}

#[test]
fn pdf_ocr_when_tools_are_available() {
    if local_tool("tesseract").is_none() || local_tool("pdftoppm").is_none() {
        eprintln!("skipping PDF OCR test: tesseract/pdftoppm not downloaded");
        return;
    }
    let tesseract = local_tool("tesseract").unwrap();
    let pdftoppm = local_tool("pdftoppm").unwrap();
    let tessdata = workspace_path("testdata/external/tesseract/tessdata");
    let output = run_str(&[
        fixture("pdf/old.pdf").to_str().unwrap(),
        fixture("pdf/new.pdf").to_str().unwrap(),
        "--ocr",
        "--tesseract",
        tesseract.to_str().unwrap(),
        "--tessdata",
        tessdata.to_str().unwrap(),
        "--pdftoppm",
        pdftoppm.to_str().unwrap(),
        "--pdf-max-pages",
        "1",
        "--no-color",
        "--detail",
        "full",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("pdf-ocr:"), "{text}");
    assert!(text.contains("# Page 1"), "{text}");
}

#[test]
fn pdf_visual_diff_when_pdftoppm_is_available() {
    if local_tool("pdftoppm").is_none() {
        eprintln!("skipping PDF visual test: pdftoppm not downloaded");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let output_dir = dir.path().join("pdf-visual");
    let pdftoppm = local_tool("pdftoppm").unwrap();
    let output = run_str(&[
        fixture("pdf/old.pdf").to_str().unwrap(),
        fixture("pdf/new.pdf").to_str().unwrap(),
        "--pdf-visual",
        "--pdftoppm",
        pdftoppm.to_str().unwrap(),
        "--pdf-output-dir",
        output_dir.to_str().unwrap(),
        "--pdf-dpi",
        "40",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("PDF visual diff"), "{text}");
    assert!(text.contains("page 1:"), "{text}");
    let json_output_dir = dir.path().join("pdf-visual-json");
    let json = run_str(&[
        fixture("pdf/old.pdf").to_str().unwrap(),
        fixture("pdf/new.pdf").to_str().unwrap(),
        "--pdf-visual",
        "--pdftoppm",
        pdftoppm.to_str().unwrap(),
        "--pdf-output-dir",
        json_output_dir.to_str().unwrap(),
        "--pdf-dpi",
        "40",
        "--pdf-max-pages",
        "1",
        "--format",
        "json",
        "--no-progress",
    ]);
    assert_eq!(json.status.code(), Some(1), "{}", stderr(&json));
    let json_text = stdout(&json);
    assert!(json_text.contains("\"visual\""), "{json_text}");
    assert!(json_text.contains("\"report_json\""), "{json_text}");
    assert!(json_text.contains("\"changed_pages\""), "{json_text}");
    assert!(output_dir.join("report.html").exists());
    assert!(output_dir.join("report.json").exists());
    assert!(output_dir.join("heatmaps/page-1.png").exists());
    let html = std::fs::read_to_string(output_dir.join("report.html")).unwrap();
    assert!(
        html.contains("data:image/png;base64,"),
        "{}",
        &html[..html.len().min(300)]
    );
    assert!(
        !html.contains("src=\"heatmaps/"),
        "report.html should embed images"
    );
    #[cfg(feature = "pdf-report")]
    {
        let pdf = std::fs::read(output_dir.join("report.pdf")).unwrap();
        assert!(pdf.starts_with(b"%PDF"));
        assert!(pdf.len() > 1000);
        let overlay = std::fs::read(output_dir.join("report-overlay.pdf")).unwrap();
        assert!(overlay.starts_with(b"%PDF"));
    }
    #[cfg(not(feature = "pdf-report"))]
    {
        assert!(!output_dir.join("report.pdf").exists());
        assert!(!output_dir.join("report-overlay.pdf").exists());
    }
    assert!(output_dir.join("overlays/page-1.png").exists());

    let vector_path = output_dir.join("report-vector.pdf");
    let vector = std::fs::read(&vector_path).unwrap();
    assert!(vector.starts_with(b"%PDF"));
    let render_dir = dir.path().join("vector-render");
    std::fs::create_dir_all(&render_dir).unwrap();
    let status = Command::new(&pdftoppm)
        .args([
            "-png",
            "-r",
            "30",
            "-f",
            "1",
            "-l",
            "1",
            vector_path.to_str().unwrap(),
            render_dir.join("page").to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());
    let rendered = std::fs::read_dir(&render_dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|e| e.to_str()) == Some("png"))
        .unwrap();
    let image = image::open(rendered).unwrap().to_rgba8();
    let red = image
        .pixels()
        .any(|pixel| pixel.0[0] > 180 && pixel.0[1] < 120 && pixel.0[2] < 120);
    assert!(red, "vector PDF should contain red overlay rectangles");
}

#[test]
fn tui_format_falls_back_when_piped() {
    let output = run_str(&[
        fixture("text/old.txt").to_str().unwrap(),
        fixture("text/new.txt").to_str().unwrap(),
        "--format",
        "tui",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let text = stdout(&output);
    assert!(text.contains("DiffEverything"), "{text}");
    assert!(text.contains("@@ "), "{text}");
    assert!(!text.contains('\x1b'), "TUI fallback leaked ANSI escapes");
}

#[cfg(feature = "remote")]
#[test]
fn sftp_known_hosts_verification() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let script = workspace_path("scripts/sftp-test-server.py");
    if !script.is_file() {
        eprintln!("skipping SFTP test: local test server script not available");
        return;
    }
    let root = workspace_path("fixtures/text");
    let temp = tempfile::tempdir().unwrap();
    let host_key_out = temp.path().join("host-key.txt");
    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
        }
    }

    let _child = match Command::new("python")
        .args([
            script.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
            "--port",
            &port.to_string(),
            "--user",
            "test",
            "--password",
            "test",
            "--host-key-out",
            host_key_out.to_str().unwrap(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => KillOnDrop(child),
        Err(_) => return,
    };
    let mut ready = false;
    for _ in 0..50 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() && host_key_out.is_file() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !ready {
        return;
    }

    let public_key = std::fs::read_to_string(&host_key_out).unwrap();
    let public_key = public_key.trim();
    let known_hosts = temp.path().join("known_hosts");
    std::fs::write(&known_hosts, format!("[127.0.0.1]:{port} {public_key}\n")).unwrap();

    let old = format!("sftp://test:test@127.0.0.1:{port}/old.txt");
    let new = format!("sftp://test:test@127.0.0.1:{port}/new.txt");
    let output = run_str(&[
        old.as_str(),
        new.as_str(),
        "--sftp-known-hosts",
        known_hosts.to_str().unwrap(),
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));

    // A known_hosts entry for the wrong host must refuse the connection.
    std::fs::write(&known_hosts, format!("[127.0.0.1]:1 {public_key}")).unwrap();
    let output = run_str(&[
        old.as_str(),
        new.as_str(),
        "--sftp-known-hosts",
        known_hosts.to_str().unwrap(),
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("not present"),
        "{}",
        stderr(&output)
    );

    // A tampered key for the same host must also be refused.
    let mut tampered = public_key.trim_end().to_string();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'A' { 'B' } else { 'A' });
    std::fs::write(&known_hosts, format!("[127.0.0.1]:{port} {tampered}\n")).unwrap();
    let output = run_str(&[
        old.as_str(),
        new.as_str(),
        "--sftp-known-hosts",
        known_hosts.to_str().unwrap(),
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("mismatch"), "{}", stderr(&output));
}

#[cfg(feature = "remote")]
#[test]
fn webdav_remote_inputs_with_local_server() {
    use tiny_http::{Response, Server};

    let server = Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let text_dir = workspace_path("fixtures/text");
    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let name = request.url().trim_start_matches('/');
            let path = text_dir.join(name);
            match std::fs::read(path) {
                Ok(bytes) => {
                    let _ = request.respond(Response::from_data(bytes));
                }
                Err(_) => {
                    let _ = request.respond(Response::empty(404));
                }
            }
        }
    });

    let old = format!("webdav://127.0.0.1:{port}/old.txt");
    let new = format!("http://127.0.0.1:{port}/new.txt");
    let output = run_str(&[old.as_str(), new.as_str(), "--no-color"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("webdav://127.0.0.1"), "{text}");
    assert!(text.contains("@@ "), "{text}");
}

#[cfg(feature = "remote")]
#[test]
fn webdav_uses_basic_auth() {
    use tiny_http::{Response, Server};

    let server = Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let text_dir = workspace_path("fixtures/text");
    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let authorized = request.headers().iter().any(|header| {
                header.field.equiv("Authorization") && header.value.as_str() == "Basic dXNlcjpwYXNz"
            });
            if !authorized {
                let _ = request.respond(Response::empty(401));
                continue;
            }
            let name = request.url().trim_start_matches('/');
            match std::fs::read(text_dir.join(name)) {
                Ok(bytes) => {
                    let _ = request.respond(Response::from_data(bytes));
                }
                Err(_) => {
                    let _ = request.respond(Response::empty(404));
                }
            }
        }
    });

    let old = format!("webdav://127.0.0.1:{port}/old.txt");
    let new = format!("http://127.0.0.1:{port}/new.txt");
    let output = run_str(&[
        old.as_str(),
        new.as_str(),
        "--remote-user",
        "user",
        "--remote-password",
        "pass",
        "--no-color",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stdout(&output).contains("@@ "), "{}", stdout(&output));
}

#[cfg(feature = "remote")]
#[test]
fn remote_inputs_with_same_file_name_do_not_collide() {
    use tiny_http::{Response, Server};

    let server = Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let dir = workspace_path("fixtures/dir");
    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let name = request.url().trim_start_matches('/');
            match std::fs::read(dir.join(name)) {
                Ok(bytes) => {
                    let _ = request.respond(Response::from_data(bytes));
                }
                Err(_) => {
                    let _ = request.respond(Response::empty(404));
                }
            }
        }
    });

    let left = format!("webdav://127.0.0.1:{port}/left/README.md");
    let right = format!("webdav://127.0.0.1:{port}/right/README.md");
    let output = run_str(&[left.as_str(), right.as_str(), "--no-color"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("added in the right side"), "{text}");
}

#[cfg(feature = "remote")]
#[test]
fn webdav_directory_recursion_with_local_server() {
    use tiny_http::{Response, Server};

    let server = Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let dir = workspace_path("fixtures/dir");
    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let url_path = request.url().trim_start_matches('/').to_string();
            if request.method().as_str() == "PROPFIND" {
                let rel = url_path.trim_end_matches('/').to_string();
                let root = dir.join(&rel);
                if !root.is_dir() {
                    let _ = request.respond(Response::empty(404));
                    continue;
                }
                let mut body =
                    String::from("<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\">");
                body.push_str(&format!(
                    "<d:response><d:href>/{rel}/</d:href><d:propstat><d:prop>\
                     <d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>\
                     </d:response>"
                ));
                for entry in std::fs::read_dir(&root).unwrap() {
                    let entry = entry.unwrap();
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let is_dir = entry.file_type().unwrap().is_dir();
                    let suffix = if is_dir { "/" } else { "" };
                    let collection = if is_dir { "<d:collection/>" } else { "" };
                    body.push_str(&format!(
                        "<d:response><d:href>/{rel}/{name}{suffix}</d:href><d:propstat><d:prop>\
                         <d:resourcetype>{collection}</d:resourcetype></d:prop></d:propstat>\
                         </d:response>"
                    ));
                }
                body.push_str("</d:multistatus>");
                let response = Response::from_string(body)
                    .with_header(
                        tiny_http::Header::from_bytes("Content-Type", "application/xml").unwrap(),
                    )
                    .with_status_code(207);
                let _ = request.respond(response);
            } else {
                match std::fs::read(dir.join(&url_path)) {
                    Ok(bytes) => {
                        let _ = request.respond(Response::from_data(bytes));
                    }
                    Err(_) => {
                        let _ = request.respond(Response::empty(404));
                    }
                }
            }
        }
    });

    let left = format!("webdav://127.0.0.1:{port}/left");
    let right = format!("webdav://127.0.0.1:{port}/right");
    let output = run_str(&[left.as_str(), right.as_str(), "--no-color"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("directory:"), "{text}");
    assert!(text.contains("old-only.txt"), "{text}");
    assert!(text.contains("new-only.txt"), "{text}");
}

#[cfg(feature = "remote")]
#[test]
fn sftp_remote_inputs_with_local_server() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let script = workspace_path("scripts/sftp-test-server.py");
    if !script.is_file() {
        eprintln!("skipping SFTP test: local test server script not available");
        return;
    }
    let root = workspace_path("fixtures/text");
    let mut child = match Command::new("python")
        .args([
            script.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
            "--port",
            &port.to_string(),
            "--user",
            "test",
            "--password",
            "test",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            eprintln!("skipping SFTP test: python unavailable ({error})");
            return;
        }
    };

    let mut ready = false;
    for _ in 0..50 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !ready {
        let _ = child.kill();
        eprintln!("skipping SFTP test: local server did not start (asyncssh missing?)");
        return;
    }

    let old = format!("sftp://test:test@127.0.0.1:{port}/old.txt");
    let new = format!("sftp://test:test@127.0.0.1:{port}/new.txt");
    let output = run_str(&[old.as_str(), new.as_str(), "--no-color"]);
    let _ = child.kill();
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("sftp://***:***@127.0.0.1"), "{text}");
    assert!(!text.contains("test:test@"), "credentials leaked: {text}");
    assert!(text.contains("@@ "), "{text}");
}

#[cfg(feature = "remote")]
#[test]
fn smb_remote_inputs_with_local_server() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let script = workspace_path("scripts/smb-test-server.py");
    if !script.is_file() {
        eprintln!("skipping SMB test: local test server script not available");
        return;
    }
    let root = workspace_path("fixtures/dir");
    let mut child = match Command::new("python")
        .args([
            script.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
            "--port",
            &port.to_string(),
            "--user",
            "test",
            "--password",
            "test",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            eprintln!("skipping SMB test: python unavailable ({error})");
            return;
        }
    };

    let mut ready = false;
    for _ in 0..50 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !ready {
        let _ = child.kill();
        eprintln!("skipping SMB test: local server did not start (impacket missing?)");
        return;
    }

    let old = format!("smb://test:test@127.0.0.1:{port}/data/left/src/main.rs");
    let new = format!("smb://test:test@127.0.0.1:{port}/data/right/src/main.rs");
    let file_output = run_str(&[old.as_str(), new.as_str(), "--no-color"]);
    let left = format!("smb://test:test@127.0.0.1:{port}/data/left");
    let right = format!("smb://test:test@127.0.0.1:{port}/data/right");
    let dir_output = run_str(&[left.as_str(), right.as_str(), "--no-color"]);
    let _ = child.kill();

    assert_eq!(
        file_output.status.code(),
        Some(1),
        "{}",
        stderr(&file_output)
    );
    let text = stdout(&file_output);
    assert!(text.contains("smb://***:***@127.0.0.1"), "{text}");
    assert!(!text.contains("test:test@"), "credentials leaked: {text}");
    assert!(text.contains("@@ "), "{text}");

    assert_eq!(dir_output.status.code(), Some(1), "{}", stderr(&dir_output));
    let text = stdout(&dir_output);
    assert!(text.contains("directory:"), "{text}");
    assert!(text.contains("old-only.txt"), "{text}");
    assert!(text.contains("new-only.txt"), "{text}");
}

#[cfg(feature = "remote")]
#[test]
fn sftp_remote_directories_with_local_server() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let script = workspace_path("scripts/sftp-test-server.py");
    if !script.is_file() {
        eprintln!("skipping SFTP test: local test server script not available");
        return;
    }
    let root = workspace_path("fixtures/dir");
    let mut child = match Command::new("python")
        .args([
            script.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
            "--port",
            &port.to_string(),
            "--user",
            "test",
            "--password",
            "test",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return,
    };
    let mut ready = false;
    for _ in 0..50 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !ready {
        let _ = child.kill();
        return;
    }

    let left = format!("sftp://test:test@127.0.0.1:{port}/left");
    let right = format!("sftp://test:test@127.0.0.1:{port}/right");
    let output = run_str(&[left.as_str(), right.as_str(), "--no-color"]);
    let _ = child.kill();
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("directory:"), "{text}");
    assert!(text.contains("old-only.txt"), "{text}");
    assert!(text.contains("new-only.txt"), "{text}");
}

#[test]
fn html_report_escapes_untrusted_text() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.txt");
    let right = dir.path().join("right.txt");
    std::fs::write(&left, "<script>alert(1)</script>\n").unwrap();
    std::fs::write(&right, "<script>alert(2)</script>\n").unwrap();

    let output = run_str(&[
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--format",
        "html",
    ]);
    let text = stdout(&output);
    assert!(text.contains("&lt;script&gt;"));
    assert!(!text.contains("<script>alert"));
}

#[test]
fn lazy_mode_matches_default_reports_and_accepts_legacy_spelling() {
    let pairs = [
        ("text/old.txt", "text/new.txt"),
        ("json/old.json", "json/new.json"),
        ("binary/old.bin", "binary/new.bin"),
        ("zip/old.zip", "zip/new.zip"),
        ("archives/links-old.tar", "archives/links-new.tar"),
        ("archives/old.tar.gz", "archives/new.tar.gz"),
        ("audio/old.wav", "audio/new.wav"),
        ("images/old.png", "images/new.png"),
        ("pdf/old.pdf", "pdf/new.pdf"),
        ("docs/old.docx", "docs/new.docx"),
        ("docs/old.pptx", "docs/new.pptx"),
        ("workbook/old.xlsx", "workbook/new.xlsx"),
        ("sqlite/old.db", "sqlite/new.db"),
        ("apk/old.apk", "apk/new.apk"),
    ];
    for (left_relative, right_relative) in pairs {
        let left = fixture(left_relative).to_string_lossy().into_owned();
        let right = fixture(right_relative).to_string_lossy().into_owned();
        let default = run_str(&[&left, &right, "--format", "json"]);
        let lazy = run_str(&[&left, &right, "--format", "json", "--lazy"]);
        assert_eq!(
            lazy.status.code(),
            default.status.code(),
            "{left_relative}/{right_relative}: {}",
            stderr(&lazy)
        );
        let mut default_value: Value = serde_json::from_slice(&default.stdout).unwrap();
        let mut lazy_value: Value = serde_json::from_slice(&lazy.stdout).unwrap();
        default_value.as_object_mut().unwrap().remove("elapsed_ms");
        lazy_value.as_object_mut().unwrap().remove("elapsed_ms");
        assert_eq!(
            lazy_value, default_value,
            "report mismatch for {left_relative}/{right_relative}"
        );
    }

    let left = fixture("text/old.txt").to_string_lossy().into_owned();
    let right = fixture("text/new.txt").to_string_lossy().into_owned();
    let legacy_spelling = run_str(&[&left, &right, "-lazy", "--quiet"]);
    assert_eq!(legacy_spelling.status.code(), Some(1));
    let help = run_str(&["--help"]);
    assert!(stdout(&help).contains("--lazy"), "{}", stdout(&help));
}

#[test]
fn new_format_families_compare_from_cli() {
    let cases = [
        ("extended/old.jsonl", "extended/new.jsonl", "jsonl"),
        ("extended/old.env", "extended/new.env", "dotenv"),
        ("extended/old.srt", "extended/new.srt", "subtitle"),
        ("extended/old.md", "extended/new.md", "markdown"),
        ("extended/old.bson", "extended/new.bson", "bson"),
        ("extended/old.tf", "extended/new.tf", "hcl"),
        ("extended/old.mid", "extended/new.mid", "midi"),
        ("extended/old.npy", "extended/new.npy", "numpy"),
        (
            "extended/old.safetensors",
            "extended/new.safetensors",
            "safetensors",
        ),
        ("extended/old.gguf", "extended/new.gguf", "gguf"),
        ("extended/old.onnx", "extended/new.onnx", "onnx"),
        ("extended/old.pem", "extended/new.pem", "certificate"),
    ];
    for (old, new, expected_format) in cases {
        let left = fixture(old).to_string_lossy().into_owned();
        let right = fixture(new).to_string_lossy().into_owned();
        let output = run_str(&[&left, &right, "--format", "json"]);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{old}/{new}: {}",
            stderr(&output)
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["root"]["body"]["type"], "structured", "{old}/{new}");
        assert_eq!(
            value["root"]["body"]["format"], expected_format,
            "{old}/{new}"
        );
        assert_eq!(
            value["warnings"].as_array().unwrap().len(),
            0,
            "{old}/{new}"
        );

        let lazy = run_str(&[&left, &right, "--format", "json", "--lazy"]);
        assert_eq!(lazy.status.code(), Some(1), "{old}/{new} lazy");
        let lazy_value: Value = serde_json::from_slice(&lazy.stdout).unwrap();
        assert_eq!(
            lazy_value["root"]["body"]["format"], expected_format,
            "{old}/{new} lazy"
        );
    }

    let help = run_str(&["--support"]);
    let text = stdout(&help);
    for name in [
        "markdown",
        "certificate",
        "safetensors",
        "gguf",
        "numpy",
        "onnx",
        "midi",
        "bson",
    ] {
        assert!(
            text.contains(name),
            "support catalog missing {name}: {text}"
        );
    }
}

#[test]
fn piped_output_has_no_ansi_escapes() {
    let output = run_str(&[
        fixture("text/old.txt").to_str().unwrap(),
        fixture("text/new.txt").to_str().unwrap(),
    ]);
    let text = stdout(&output);
    assert!(
        !text.contains('\x1b'),
        "color escapes leaked into piped output"
    );
}

#[test]
fn bench_runs_official_case_matrix_and_rejects_positional_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        (
            "text-prefix",
            "text-prefix/left.txt",
            "text-prefix/right.txt",
        ),
        (
            "text-prefix-large",
            "text-prefix-large/left.txt",
            "text-prefix-large/right.txt",
        ),
        (
            "text-insert",
            "text-insert/left.txt",
            "text-insert/right.txt",
        ),
        (
            "json-large",
            "json-large/left.json",
            "json-large/right.json",
        ),
        ("directory-10k", "directory-10k/left", "directory-10k/right"),
        ("zip-10k", "zip-10k/left.zip", "zip-10k/right.zip"),
        ("tar-10k", "tar-10k/left.tar", "tar-10k/right.tar"),
        ("pdf-1000", "pdf-1000/left.pdf", "pdf-1000/right.pdf"),
        ("docx-1000", "docx-1000/left.docx", "docx-1000/right.docx"),
        (
            "docx-multipart",
            "docx-multipart/left.docx",
            "docx-multipart/right.docx",
        ),
        (
            "odt-multipart",
            "odt-multipart/left.odt",
            "odt-multipart/right.odt",
        ),
        ("pptx-500", "pptx-500/left.pptx", "pptx-500/right.pptx"),
        ("xlsx-100", "xlsx-100/left.xlsx", "xlsx-100/right.xlsx"),
    ];
    for (_, left, right) in cases {
        let left_path = dir.path().join(left);
        let right_path = dir.path().join(right);
        std::fs::create_dir_all(left_path.parent().unwrap()).unwrap();
        std::fs::write(&left_path, b"left\n").unwrap();
        std::fs::write(&right_path, b"right\n").unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_diff-everything"))
        .arg("--bench")
        .env("DIFF_EVERYTHING_BENCH_CORPUS", dir.path())
        .output()
        .expect("failed to run --bench");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("DiffEverything official benchmark"), "{text}");
    for (case, _, _) in cases {
        assert!(text.contains(case), "missing {case} in {text}");
    }
    assert!(text.contains("expanded_mb"), "{text}");

    let help = run_str(&["--help"]);
    assert!(stdout(&help).contains("--bench"), "{}", stdout(&help));

    let conflict = run_str(&["--bench", "left", "right"]);
    assert_eq!(conflict.status.code(), Some(2), "{}", stdout(&conflict));
    assert!(
        stderr(&conflict).contains("--bench"),
        "{}",
        stderr(&conflict)
    );
}

#[test]
fn sha_flags_compare_only_selected_hash_values() {
    let dir = tempfile::tempdir().unwrap();
    let left_path = dir.path().join("left.bin");
    let same_path = dir.path().join("same.bin");
    let right_path = dir.path().join("right.bin");
    std::fs::write(&left_path, b"hello").unwrap();
    std::fs::write(&same_path, b"hello").unwrap();
    std::fs::write(&right_path, b"hello world").unwrap();
    let left = left_path.to_str().unwrap();
    let same = same_path.to_str().unwrap();
    let right = right_path.to_str().unwrap();
    let hello_sha256 = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    let equal = run_str(&[left, same, "--sha256", "--no-color"]);
    assert_eq!(equal.status.code(), Some(0), "{}", stderr(&equal));
    let text = stdout(&equal);
    assert!(text.contains("SHA256"), "{text}");
    assert!(text.contains(hello_sha256), "{text}");
    assert!(!text.contains("alpha"), "{text}");

    let different = run_str(&[left, right, "--sha256", "--format", "json"]);
    assert_eq!(different.status.code(), Some(1), "{}", stderr(&different));
    let value: Value = serde_json::from_slice(&different.stdout).unwrap();
    assert_eq!(value["status"], "different");
    assert_eq!(value["root"]["body"]["type"], "hash");
    assert_eq!(value["root"]["body"]["algorithm"], "sha256");
    assert_eq!(value["root"]["body"]["bits"], 256);
    assert_eq!(value["root"]["body"]["left"], hello_sha256);
    assert_ne!(value["root"]["body"]["right"], hello_sha256);
    assert_eq!(value["root"]["body"]["equal"], false);

    let sha128 = run_str(&[left, same, "--sha128", "--format", "json"]);
    assert_eq!(sha128.status.code(), Some(0), "{}", stderr(&sha128));
    let value: Value = serde_json::from_slice(&sha128.stdout).unwrap();
    assert_eq!(value["root"]["body"]["algorithm"], "sha128");
    assert_eq!(value["root"]["body"]["bits"], 128);
    assert_eq!(value["root"]["body"]["left"], &hello_sha256[..32]);
    assert_eq!(value["root"]["body"]["right"], &hello_sha256[..32]);

    let both = run_str(&[left, same, "--sha128", "--sha256"]);
    assert_eq!(both.status.code(), Some(2), "{}", stdout(&both));
    let conflict = run_str(&[left, same, "--sha256", "--sync", "left-to-right"]);
    assert_eq!(conflict.status.code(), Some(2), "{}", stdout(&conflict));
    assert!(
        stderr(&conflict).contains("cannot be combined"),
        "{}",
        stderr(&conflict)
    );

    let help = run_str(&["--help"]);
    let help_text = stdout(&help);
    assert!(help_text.contains("--sha128"), "{help_text}");
    assert!(help_text.contains("--sha256"), "{help_text}");
    assert!(help_text.contains("SHA-128"), "{help_text}");

    let tree_left = dir.path().join("tree-left");
    let tree_right = dir.path().join("tree-right");
    for root in [&tree_left, &tree_right] {
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), b"alpha").unwrap();
        std::fs::write(root.join("sub/b.txt"), b"beta").unwrap();
        std::fs::write(root.join("ignored.log"), b"log").unwrap();
    }
    let tree_equal = run_str(&[
        tree_left.to_str().unwrap(),
        tree_right.to_str().unwrap(),
        "--sha256",
        "--exclude",
        "*.log",
        "--quiet",
    ]);
    assert_eq!(tree_equal.status.code(), Some(0), "{}", stderr(&tree_equal));
    std::fs::write(tree_right.join("ignored.log"), b"changed log").unwrap();
    let excluded_equal = run_str(&[
        tree_left.to_str().unwrap(),
        tree_right.to_str().unwrap(),
        "--sha256",
        "--exclude",
        "*.log",
        "--quiet",
    ]);
    assert_eq!(
        excluded_equal.status.code(),
        Some(0),
        "{}",
        stderr(&excluded_equal)
    );
    std::fs::write(tree_right.join("sub/b.txt"), b"beta changed").unwrap();
    let tree_different = run_str(&[
        tree_left.to_str().unwrap(),
        tree_right.to_str().unwrap(),
        "--sha256",
        "--exclude",
        "*.log",
        "--quiet",
    ]);
    assert_eq!(
        tree_different.status.code(),
        Some(1),
        "{}",
        stderr(&tree_different)
    );
}
