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
        "rs" => ("rust", diff_packed_syntax::rust()?),
        #[cfg(feature = "lang-python")]
        "py" | "pyi" => ("python", diff_packed_syntax::python()?),
        #[cfg(feature = "lang-javascript")]
        "js" | "jsx" | "mjs" | "cjs" => ("javascript", diff_packed_syntax::javascript()?),
        #[cfg(feature = "lang-typescript")]
        "ts" => ("typescript", diff_packed_syntax::typescript()?),
        #[cfg(feature = "lang-typescript")]
        "tsx" => ("tsx", diff_packed_syntax::tsx()?),
        #[cfg(feature = "lang-c")]
        "c" | "h" => ("c", diff_packed_syntax::c()?),
        #[cfg(feature = "lang-cpp")]
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => ("cpp", diff_packed_syntax::cpp()?),
        #[cfg(feature = "lang-go")]
        "go" => ("go", diff_packed_syntax::go()?),
        #[cfg(feature = "lang-java")]
        "java" => ("java", diff_packed_syntax::java()?),
        #[cfg(feature = "lang-bash")]
        "sh" | "bash" | "zsh" | "fish" => ("bash", diff_packed_syntax::bash()?),
        #[cfg(feature = "lang-ruby")]
        "rb" => ("ruby", diff_packed_syntax::ruby()?),
        #[cfg(feature = "lang-c-sharp")]
        "cs" => ("csharp", diff_packed_syntax::c_sharp()?),
        #[cfg(feature = "lang-swift")]
        "swift" => ("swift", diff_packed_syntax::swift()?),
        #[cfg(feature = "lang-lua")]
        "lua" => ("lua", diff_packed_syntax::lua()?),
        #[cfg(feature = "lang-kotlin")]
        "kt" | "kts" => ("kotlin", diff_packed_syntax::kotlin()?),
        #[cfg(feature = "lang-php")]
        "php" | "phtml" => ("php", diff_packed_syntax::php()?),
        #[cfg(feature = "lang-sql")]
        "sql" => ("sql", diff_packed_syntax::sql()?),
        #[cfg(feature = "lang-powershell")]
        "ps1" | "psm1" | "psd1" => ("powershell", diff_packed_syntax::powershell()?),
        #[cfg(feature = "lang-scala")]
        "scala" | "sc" => ("scala", diff_packed_syntax::scala()?),
        #[cfg(feature = "lang-dart")]
        "dart" => ("dart", diff_packed_syntax::dart()?),
        #[cfg(feature = "lang-elixir")]
        "ex" | "exs" => ("elixir", diff_packed_syntax::elixir()?),
        #[cfg(feature = "lang-haskell")]
        "hs" | "lhs" => ("haskell", diff_packed_syntax::haskell()?),
        #[cfg(feature = "lang-zig")]
        "zig" => ("zig", diff_packed_syntax::zig()?),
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
