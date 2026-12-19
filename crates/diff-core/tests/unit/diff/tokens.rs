//! Unit tests for this module, compiled as its child through `#[path]`.
#![cfg(feature = "lang-rust")]
use super::*;

#[test]
fn tokenizes_rust() {
    let source = "fn main() { let value = 1; println!(\"{value}\"); }";
    let language: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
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
    let language = tree_sitter_rust::LANGUAGE.into();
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
    for (name, language_name) in expected {
        let (language, _) = language_for_name(name).unwrap();
        assert_eq!(language, language_name);
    }
}

#[test]
fn ignores_comments_when_requested() {
    let source = "fn main() { /* comment */ let value = 1; }";
    let language: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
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
    let language: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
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
