use crate::model::TextTag;
use similar::{Algorithm, DiffOp, capture_diff_slices};

#[derive(Debug, Clone)]
pub struct TokenDiffResult {
    pub language: String,
    pub added_tokens: usize,
    pub removed_tokens: usize,
    pub chunks: Vec<TokenChunkResult>,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct TokenChunkResult {
    pub tag: TextTag,
    pub text: String,
}

#[derive(Debug, Clone, Copy)]
pub struct TokenizeOptions {
    pub ignore_comments: bool,
    pub max_tokens: usize,
}

impl Default for TokenizeOptions {
    fn default() -> Self {
        Self {
            ignore_comments: false,
            max_tokens: 200_000,
        }
    }
}

pub struct Token {
    pub text: String,
    pub kind: String,
}

#[allow(unreachable_code)]
pub fn language_for_name(name: &str) -> Option<(&'static str, tree_sitter::Language)> {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, ext)| ext).unwrap_or(&lower);
    let language = match ext {
        #[cfg(feature = "lang-rust")]
        "rs" => ("rust", tree_sitter_rust::LANGUAGE.into()),
        #[cfg(feature = "lang-python")]
        "py" | "pyi" => ("python", tree_sitter_python::LANGUAGE.into()),
        #[cfg(feature = "lang-javascript")]
        "js" | "jsx" | "mjs" | "cjs" => ("javascript", tree_sitter_javascript::LANGUAGE.into()),
        #[cfg(feature = "lang-typescript")]
        "ts" => (
            "typescript",
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        ),
        #[cfg(feature = "lang-typescript")]
        "tsx" => ("tsx", tree_sitter_typescript::LANGUAGE_TSX.into()),
        #[cfg(feature = "lang-c")]
        "c" | "h" => ("c", tree_sitter_c::LANGUAGE.into()),
        #[cfg(feature = "lang-cpp")]
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => ("cpp", tree_sitter_cpp::LANGUAGE.into()),
        #[cfg(feature = "lang-go")]
        "go" => ("go", tree_sitter_go::LANGUAGE.into()),
        #[cfg(feature = "lang-java")]
        "java" => ("java", tree_sitter_java::LANGUAGE.into()),
        #[cfg(feature = "lang-bash")]
        "sh" | "bash" | "zsh" | "fish" => ("bash", tree_sitter_bash::LANGUAGE.into()),
        #[cfg(feature = "lang-ruby")]
        "rb" => ("ruby", tree_sitter_ruby::LANGUAGE.into()),
        #[cfg(feature = "lang-c-sharp")]
        "cs" => ("csharp", tree_sitter_c_sharp::LANGUAGE.into()),
        #[cfg(feature = "lang-swift")]
        "swift" => ("swift", tree_sitter_swift::LANGUAGE.into()),
        #[cfg(feature = "lang-lua")]
        "lua" => ("lua", tree_sitter_lua::LANGUAGE.into()),
        #[cfg(feature = "lang-kotlin")]
        "kt" | "kts" => ("kotlin", tree_sitter_kotlin_ng::LANGUAGE.into()),
        #[cfg(feature = "lang-php")]
        "php" | "phtml" => ("php", tree_sitter_php::LANGUAGE_PHP.into()),
        #[cfg(feature = "lang-sql")]
        "sql" => ("sql", tree_sitter_sequel::LANGUAGE.into()),
        #[cfg(feature = "lang-powershell")]
        "ps1" | "psm1" | "psd1" => ("powershell", tree_sitter_powershell::LANGUAGE.into()),
        #[cfg(feature = "lang-scala")]
        "scala" | "sc" => ("scala", tree_sitter_scala::LANGUAGE.into()),
        #[cfg(feature = "lang-dart")]
        "dart" => ("dart", tree_sitter_dart::LANGUAGE.into()),
        #[cfg(feature = "lang-elixir")]
        "ex" | "exs" => ("elixir", tree_sitter_elixir::LANGUAGE.into()),
        #[cfg(feature = "lang-haskell")]
        "hs" | "lhs" => ("haskell", tree_sitter_haskell::LANGUAGE.into()),
        #[cfg(feature = "lang-zig")]
        "zig" => ("zig", tree_sitter_zig::LANGUAGE.into()),
        _ => return None,
    };
    Some(language)
}

pub fn tokenize(
    source: &str,
    language: &tree_sitter::Language,
    options: TokenizeOptions,
) -> std::result::Result<Vec<Token>, String> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(language)
        .map_err(|error| error.to_string())?;
    let tree = parser
        .parse(source, None)
        .ok_or_else(|| "tree-sitter returned no tree".to_string())?;

    collect_tokens(tree.root_node(), source.as_bytes(), options)
}

fn collect_tokens(
    root: tree_sitter::Node<'_>,
    source: &[u8],
    options: TokenizeOptions,
) -> std::result::Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        let ignored = options.ignore_comments && node.kind().contains("comment");
        if !ignored {
            if node.child_count() == 0 {
                let kind = node.kind();
                let text = node.utf8_text(source).unwrap_or("").trim();
                if !text.is_empty() {
                    if tokens.len() >= options.max_tokens {
                        return Err(format!(
                            "token limit exceeded ({} > {})",
                            tokens.len() + 1,
                            options.max_tokens
                        ));
                    }
                    tokens.push(Token {
                        text: text.to_string(),
                        kind: kind.to_string(),
                    });
                }
            } else if cursor.goto_first_child() {
                continue;
            }
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return Ok(tokens);
            }
        }
    }
}

pub fn compare_token_streams(
    language: &str,
    left: &[Token],
    right: &[Token],
    max_chunks: usize,
) -> TokenDiffResult {
    let left_texts: Vec<&str> = left.iter().map(|token| token.text.as_str()).collect();
    let right_texts: Vec<&str> = right.iter().map(|token| token.text.as_str()).collect();
    let ops = capture_diff_slices(Algorithm::Myers, &left_texts, &right_texts);

    let mut chunks = Vec::new();
    let mut added_tokens = 0;
    let mut removed_tokens = 0;
    let mut truncated = false;

    for op in ops {
        match op {
            DiffOp::Equal {
                old_index,
                len,
                new_index: _,
            } => {
                if len == 0 {
                    continue;
                }
                push_chunk(
                    &mut chunks,
                    &mut truncated,
                    max_chunks,
                    TextTag::Equal,
                    join_tokens(&left_texts[old_index..old_index + len]),
                );
            }
            DiffOp::Delete {
                old_index, old_len, ..
            } => {
                removed_tokens += old_len;
                push_chunk(
                    &mut chunks,
                    &mut truncated,
                    max_chunks,
                    TextTag::Delete,
                    join_tokens(&left_texts[old_index..old_index + old_len]),
                );
            }
            DiffOp::Insert {
                new_index, new_len, ..
            } => {
                added_tokens += new_len;
                push_chunk(
                    &mut chunks,
                    &mut truncated,
                    max_chunks,
                    TextTag::Insert,
                    join_tokens(&right_texts[new_index..new_index + new_len]),
                );
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                removed_tokens += old_len;
                added_tokens += new_len;
                push_chunk(
                    &mut chunks,
                    &mut truncated,
                    max_chunks,
                    TextTag::Delete,
                    join_tokens(&left_texts[old_index..old_index + old_len]),
                );
                push_chunk(
                    &mut chunks,
                    &mut truncated,
                    max_chunks,
                    TextTag::Insert,
                    join_tokens(&right_texts[new_index..new_index + new_len]),
                );
            }
        }
    }

    TokenDiffResult {
        language: language.to_string(),
        added_tokens,
        removed_tokens,
        chunks,
        truncated,
    }
}

fn push_chunk(
    chunks: &mut Vec<TokenChunkResult>,
    truncated: &mut bool,
    max_chunks: usize,
    tag: TextTag,
    text: String,
) {
    if text.is_empty() {
        return;
    }
    if chunks.len() >= max_chunks {
        *truncated = true;
        return;
    }
    chunks.push(TokenChunkResult { tag, text });
}

fn join_tokens(tokens: &[&str]) -> String {
    if tokens.len() <= 60 {
        return tokens.join(" ");
    }
    let head = tokens[..30].join(" ");
    let tail = tokens[tokens.len() - 30..].join(" ");
    format!("{head} ... {tail}")
}

#[cfg(test)]
#[path = "../../tests/unit/diff/tokens.rs"]
mod tests;
