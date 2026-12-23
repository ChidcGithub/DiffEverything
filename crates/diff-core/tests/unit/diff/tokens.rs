//! Unit tests for this module, compiled as its child through `#[path]`.
#![cfg(feature = "lang-rust")]
use super::*;

#[test]
fn tokenizes_rust() {
    let source = "fn main() { let value = 1; println!(\"{value}\"); }";
    let language: tree_sitter::Language = diff_packed_syntax::rust().expect("rust grammar");
    let tokens = tokenize(source, &language, TokenizeOptions::default()).unwrap();
    let texts: Vec<&str> = tokens.iter().map(|token| token.text.as_str()).collect();
    assert!(texts.contains(&"fn"));
    assert!(texts.contains(&"main"));
    assert!(texts.contains(&"let"));
    assert!(texts.contains(&"value"));
}

#[test]
fn detects_syntax_change() {
    let left = "fn main() { let value = 1; }";
    let right = "fn main() { let value = 2; }";
    let language = diff_packed_syntax::rust().expect("rust grammar");
    let left_tokens = tokenize(left, &language, TokenizeOptions::default()).unwrap();
    let right_tokens = tokenize(right, &language, TokenizeOptions::default()).unwrap();
    let diff = compare_token_streams("rust", &left_tokens, &right_tokens, 100);
    assert_eq!(diff.removed_tokens, 1);
    assert_eq!(diff.added_tokens, 1);
    assert!(diff.chunks.iter().any(|chunk| chunk.tag == TextTag::Delete));
    assert!(diff.chunks.iter().any(|chunk| chunk.tag == TextTag::Insert));
    assert!(!diff.truncated);
}

#[test]
fn maps_additional_languages() {
    let mut expected = vec![("init.lua", "lua")];
    #[cfg(feature = "lang-bash")]
    expected.push(("script.sh", "bash"));
    #[cfg(feature = "lang-ruby")]
    expected.push(("app.rb", "ruby"));
    #[cfg(feature = "lang-c-sharp")]
    expected.push(("Program.cs", "csharp"));
    #[cfg(feature = "lang-swift")]
    expected.push(("main.swift", "swift"));
    #[cfg(feature = "lang-c")]
    expected.push(("main.c", "c"));
    #[cfg(feature = "lang-cpp")]
    expected.push(("main.cpp", "cpp"));
    #[cfg(feature = "lang-go")]
    expected.push(("main.go", "go"));
    #[cfg(feature = "lang-java")]
    expected.push(("Main.java", "java"));
    #[cfg(feature = "lang-javascript")]
    expected.push(("app.js", "javascript"));
    #[cfg(feature = "lang-typescript")]
    expected.extend([("app.ts", "typescript"), ("app.tsx", "tsx")]);
    #[cfg(feature = "lang-python")]
    expected.push(("app.py", "python"));
    #[cfg(feature = "lang-kotlin")]
    expected.extend([("Main.kt", "kotlin"), ("build.gradle.kts", "kotlin")]);
    #[cfg(feature = "lang-php")]
    expected.extend([("index.php", "php"), ("index.phtml", "php")]);
    #[cfg(feature = "lang-sql")]
    expected.push(("schema.sql", "sql"));
    #[cfg(feature = "lang-powershell")]
    expected.extend([
        ("script.ps1", "powershell"),
        ("module.psm1", "powershell"),
        ("data.psd1", "powershell"),
    ]);
    #[cfg(feature = "lang-scala")]
    expected.extend([("Main.scala", "scala"), ("script.sc", "scala")]);
    #[cfg(feature = "lang-dart")]
    expected.push(("main.dart", "dart"));
    #[cfg(feature = "lang-elixir")]
    expected.extend([("lib.ex", "elixir"), ("test.exs", "elixir")]);
    #[cfg(feature = "lang-haskell")]
    expected.extend([("Main.hs", "haskell"), ("Main.lhs", "haskell")]);
    #[cfg(feature = "lang-zig")]
    expected.push(("main.zig", "zig"));
    for (name, language_name) in expected {
        let (language, _) = language_for_name(name).unwrap();
        assert_eq!(language, language_name);
    }
}

#[cfg(feature = "lang-kotlin")]
#[test]
fn tokenizes_kotlin_and_ignores_comments() {
    let source = "fun main() {\n    // note\n    val value = 1\n}";
    let (_, language) = language_for_name("Main.kt").unwrap();
    let tokens = tokenize(source, &language, TokenizeOptions::default()).unwrap();
    let texts: Vec<&str> = tokens.iter().map(|token| token.text.as_str()).collect();
    assert!(texts.contains(&"fun"));
    assert!(texts.contains(&"val"));
    assert!(texts.contains(&"value"));
    assert!(tokens.iter().any(|token| token.kind.contains("comment")));
    let filtered = tokenize(
        source,
        &language,
        TokenizeOptions {
            ignore_comments: true,
            max_tokens: 1000,
        },
    )
    .unwrap();
    assert!(!filtered.iter().any(|token| token.kind.contains("comment")));
}

#[cfg(feature = "lang-php")]
#[test]
fn tokenizes_php_and_ignores_comments() {
    let source = "<?php\n// note\n$value = 1;\necho $value;\n";
    let (_, language) = language_for_name("index.php").unwrap();
    let tokens = tokenize(source, &language, TokenizeOptions::default()).unwrap();
    let texts: Vec<&str> = tokens.iter().map(|token| token.text.as_str()).collect();
    assert!(texts.contains(&"echo"));
    assert!(texts.contains(&"value"));
    assert!(tokens.iter().any(|token| token.kind.contains("comment")));
    let filtered = tokenize(
        source,
        &language,
        TokenizeOptions {
            ignore_comments: true,
            max_tokens: 1000,
        },
    )
    .unwrap();
    assert!(!filtered.iter().any(|token| token.kind.contains("comment")));
}

#[cfg(feature = "lang-sql")]
#[test]
fn tokenizes_sql_and_ignores_comments() {
    let source = "SELECT id FROM users; -- note\n";
    let (_, language) = language_for_name("schema.sql").unwrap();
    let tokens = tokenize(source, &language, TokenizeOptions::default()).unwrap();
    let texts: Vec<&str> = tokens.iter().map(|token| token.text.as_str()).collect();
    assert!(texts.contains(&"SELECT"));
    assert!(texts.contains(&"FROM"));
    assert!(texts.contains(&"users"));
    assert!(tokens.iter().any(|token| token.kind.contains("comment")));
    let filtered = tokenize(
        source,
        &language,
        TokenizeOptions {
            ignore_comments: true,
            max_tokens: 1000,
        },
    )
    .unwrap();
    assert!(!filtered.iter().any(|token| token.kind.contains("comment")));
}

#[cfg(feature = "lang-powershell")]
#[test]
fn tokenizes_powershell_and_ignores_comments() {
    let source = "function Get-Value {\n    # note\n    return 1\n}";
    let (_, language) = language_for_name("script.ps1").unwrap();
    let tokens = tokenize(source, &language, TokenizeOptions::default()).unwrap();
    let texts: Vec<&str> = tokens.iter().map(|token| token.text.as_str()).collect();
    assert!(texts.contains(&"function"));
    assert!(texts.contains(&"return"));
    assert!(texts.contains(&"1"));
    assert!(tokens.iter().any(|token| token.kind.contains("comment")));
    let filtered = tokenize(
        source,
        &language,
        TokenizeOptions {
            ignore_comments: true,
            max_tokens: 1000,
        },
    )
    .unwrap();
    assert!(!filtered.iter().any(|token| token.kind.contains("comment")));
}

#[cfg(feature = "lang-scala")]
#[test]
fn tokenizes_scala() {
    let source = "object Main { val value = 1 } // note";
    let (_, language) = language_for_name("Main.scala").unwrap();
    let tokens = tokenize(source, &language, TokenizeOptions::default()).unwrap();
    let texts: Vec<&str> = tokens.iter().map(|token| token.text.as_str()).collect();
    assert!(texts.contains(&"object"));
    assert!(texts.contains(&"val"));
    assert!(texts.contains(&"value"));
}

#[cfg(feature = "lang-dart")]
#[test]
fn tokenizes_dart() {
    let source = "void main() { final value = 1; } // note";
    let (_, language) = language_for_name("main.dart").unwrap();
    let tokens = tokenize(source, &language, TokenizeOptions::default()).unwrap();
    let texts: Vec<&str> = tokens.iter().map(|token| token.text.as_str()).collect();
    assert!(texts.contains(&"void"));
    assert!(texts.contains(&"final"));
    assert!(texts.contains(&"value"));
}

#[cfg(feature = "lang-elixir")]
#[test]
fn tokenizes_elixir() {
    let source = "defmodule Demo do\n  # note\n  def value, do: 1\nend";
    let (_, language) = language_for_name("lib.ex").unwrap();
    let tokens = tokenize(source, &language, TokenizeOptions::default()).unwrap();
    let texts: Vec<&str> = tokens.iter().map(|token| token.text.as_str()).collect();
    assert!(texts.contains(&"defmodule"));
    assert!(texts.contains(&"value"));
    assert!(texts.contains(&"1"));
}

#[cfg(feature = "lang-haskell")]
#[test]
fn tokenizes_haskell() {
    let source = "module Main where\n-- note\nvalue = 1";
    let (_, language) = language_for_name("Main.hs").unwrap();
    let tokens = tokenize(source, &language, TokenizeOptions::default()).unwrap();
    let texts: Vec<&str> = tokens.iter().map(|token| token.text.as_str()).collect();
    assert!(texts.contains(&"module"));
    assert!(texts.contains(&"value"));
    assert!(texts.contains(&"="));
}

#[cfg(feature = "lang-zig")]
#[test]
fn tokenizes_zig() {
    let source = "const value = 1; // note";
    let (_, language) = language_for_name("main.zig").unwrap();
    let tokens = tokenize(source, &language, TokenizeOptions::default()).unwrap();
    let texts: Vec<&str> = tokens.iter().map(|token| token.text.as_str()).collect();
    assert!(texts.contains(&"const"));
    assert!(texts.contains(&"value"));
    assert!(texts.contains(&"1"));
}

#[test]
fn ignores_comments_when_requested() {
    let source = "fn main() { /* comment */ let value = 1; }";
    let language: tree_sitter::Language = diff_packed_syntax::rust().expect("rust grammar");
    let tokens = tokenize(
        source,
        &language,
        TokenizeOptions {
            ignore_comments: true,
            max_tokens: 1000,
        },
    )
    .unwrap();
    assert!(!tokens.iter().any(|token| token.kind.contains("comment")));
}

#[test]
fn enforces_token_limit_at_the_boundary_while_collecting() {
    let source = "fn main() { let value = 1; let other = 2; }";
    let language: tree_sitter::Language = diff_packed_syntax::rust().expect("rust grammar");
    let all = tokenize(source, &language, TokenizeOptions::default()).unwrap();
    assert!(all.len() > 4);
    let exact = tokenize(
        source,
        &language,
        TokenizeOptions {
            ignore_comments: false,
            max_tokens: all.len(),
        },
    )
    .unwrap();
    assert_eq!(exact.len(), all.len());
    let limit = all.len() - 1;
    let error = tokenize(
        source,
        &language,
        TokenizeOptions {
            ignore_comments: false,
            max_tokens: limit,
        },
    )
    .err()
    .expect("token limit should be exceeded");
    assert_eq!(
        error,
        format!("token limit exceeded ({} > {limit})", all.len())
    );
    let zero = tokenize(
        "fn main() {}",
        &language,
        TokenizeOptions {
            ignore_comments: false,
            max_tokens: 0,
        },
    )
    .err()
    .expect("zero token limit should reject tokens");
    assert_eq!(zero, "token limit exceeded (1 > 0)");
    let empty = tokenize(
        "",
        &language,
        TokenizeOptions {
            ignore_comments: false,
            max_tokens: 0,
        },
    )
    .unwrap();
    assert!(empty.is_empty());
}
