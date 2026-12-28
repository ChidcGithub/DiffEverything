//! Packed tree-sitter language data with in-memory decompression.
//!
//! This crate is the only FFI boundary for runtime language construction;
//! the surrounding workspace crates keep `#![forbid(unsafe_code)]`.
#![allow(unsafe_code)]

#[cfg(any(
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-c-sharp",
    feature = "lang-cpp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-go",
    feature = "lang-haskell",
    feature = "lang-java",
    feature = "lang-javascript",
    feature = "lang-kotlin",
    feature = "lang-lua",
    feature = "lang-php",
    feature = "lang-powershell",
    feature = "lang-python",
    feature = "lang-ruby",
    feature = "lang-rust",
    feature = "lang-scala",
    feature = "lang-sql",
    feature = "lang-swift",
    feature = "lang-typescript",
    feature = "lang-zig"
))]
use flate2::read::ZlibDecoder;
#[cfg(any(
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-c-sharp",
    feature = "lang-cpp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-go",
    feature = "lang-haskell",
    feature = "lang-java",
    feature = "lang-javascript",
    feature = "lang-kotlin",
    feature = "lang-lua",
    feature = "lang-php",
    feature = "lang-powershell",
    feature = "lang-python",
    feature = "lang-ruby",
    feature = "lang-rust",
    feature = "lang-scala",
    feature = "lang-sql",
    feature = "lang-swift",
    feature = "lang-typescript",
    feature = "lang-zig"
))]
use std::io::Read;
#[cfg(any(
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-c-sharp",
    feature = "lang-cpp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-go",
    feature = "lang-haskell",
    feature = "lang-java",
    feature = "lang-javascript",
    feature = "lang-kotlin",
    feature = "lang-lua",
    feature = "lang-php",
    feature = "lang-powershell",
    feature = "lang-python",
    feature = "lang-ruby",
    feature = "lang-rust",
    feature = "lang-scala",
    feature = "lang-sql",
    feature = "lang-swift",
    feature = "lang-typescript",
    feature = "lang-zig"
))]
use std::sync::OnceLock;
#[cfg(any(
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-c-sharp",
    feature = "lang-cpp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-go",
    feature = "lang-haskell",
    feature = "lang-java",
    feature = "lang-javascript",
    feature = "lang-kotlin",
    feature = "lang-lua",
    feature = "lang-php",
    feature = "lang-powershell",
    feature = "lang-python",
    feature = "lang-ruby",
    feature = "lang-rust",
    feature = "lang-scala",
    feature = "lang-sql",
    feature = "lang-swift",
    feature = "lang-typescript",
    feature = "lang-zig"
))]
use tree_sitter::Language;
#[cfg(any(
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-c-sharp",
    feature = "lang-cpp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-go",
    feature = "lang-haskell",
    feature = "lang-java",
    feature = "lang-javascript",
    feature = "lang-kotlin",
    feature = "lang-lua",
    feature = "lang-php",
    feature = "lang-powershell",
    feature = "lang-python",
    feature = "lang-ruby",
    feature = "lang-rust",
    feature = "lang-scala",
    feature = "lang-sql",
    feature = "lang-swift",
    feature = "lang-typescript",
    feature = "lang-zig"
))]
use tree_sitter_language::LanguageFn;

#[cfg(any(
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-c-sharp",
    feature = "lang-cpp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-go",
    feature = "lang-haskell",
    feature = "lang-java",
    feature = "lang-javascript",
    feature = "lang-kotlin",
    feature = "lang-lua",
    feature = "lang-php",
    feature = "lang-powershell",
    feature = "lang-python",
    feature = "lang-ruby",
    feature = "lang-rust",
    feature = "lang-scala",
    feature = "lang-sql",
    feature = "lang-swift",
    feature = "lang-typescript",
    feature = "lang-zig"
))]
/// Upper bound for a single decompressed grammar blob. The largest bundled
/// grammar is roughly 13 MiB; this guards against accidental or corrupted
/// compression bombs reaching the C language builder.
const MAX_DECOMPRESSED_BLOB_BYTES: u64 = 64 * 1024 * 1024;

#[cfg(any(
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-c-sharp",
    feature = "lang-cpp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-go",
    feature = "lang-haskell",
    feature = "lang-java",
    feature = "lang-javascript",
    feature = "lang-kotlin",
    feature = "lang-lua",
    feature = "lang-php",
    feature = "lang-powershell",
    feature = "lang-python",
    feature = "lang-ruby",
    feature = "lang-rust",
    feature = "lang-scala",
    feature = "lang-sql",
    feature = "lang-swift",
    feature = "lang-typescript",
    feature = "lang-zig"
))]
fn load_language(
    blob: &'static [u8],
    init: unsafe extern "C" fn(*const u8, usize) -> i32,
    get_fn: unsafe extern "C" fn() -> *const (),
) -> Option<Language> {
    let mut raw = Vec::new();
    ZlibDecoder::new(blob)
        .take(MAX_DECOMPRESSED_BLOB_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_DECOMPRESSED_BLOB_BYTES {
        return None;
    }
    let ready = unsafe { init(raw.as_ptr(), raw.len()) };
    if ready == 0 {
        return None;
    }
    let builder = unsafe { LanguageFn::from_raw(get_fn) };
    Some(Language::new(builder))
}

#[cfg(feature = "lang-bash")]
mod bash_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_bash(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_bash() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/bash.zlib"),
                    de_init_bash,
                    de_language_fn_bash,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-bash")]
pub fn bash() -> Option<Language> {
    bash_lang::language()
}

#[cfg(feature = "lang-c")]
mod c_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_c(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_c() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/c.zlib"),
                    de_init_c,
                    de_language_fn_c,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-c")]
pub fn c() -> Option<Language> {
    c_lang::language()
}

#[cfg(feature = "lang-c-sharp")]
mod c_sharp_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_c_sharp(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_c_sharp() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/c-sharp.zlib"),
                    de_init_c_sharp,
                    de_language_fn_c_sharp,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-c-sharp")]
pub fn c_sharp() -> Option<Language> {
    c_sharp_lang::language()
}

#[cfg(feature = "lang-cpp")]
mod cpp_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_cpp(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_cpp() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/cpp.zlib"),
                    de_init_cpp,
                    de_language_fn_cpp,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-cpp")]
pub fn cpp() -> Option<Language> {
    cpp_lang::language()
}

#[cfg(feature = "lang-dart")]
mod dart_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_dart(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_dart() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/dart.zlib"),
                    de_init_dart,
                    de_language_fn_dart,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-dart")]
pub fn dart() -> Option<Language> {
    dart_lang::language()
}

#[cfg(feature = "lang-elixir")]
mod elixir_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_elixir(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_elixir() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/elixir.zlib"),
                    de_init_elixir,
                    de_language_fn_elixir,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-elixir")]
pub fn elixir() -> Option<Language> {
    elixir_lang::language()
}

#[cfg(feature = "lang-go")]
mod go_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_go(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_go() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/go.zlib"),
                    de_init_go,
                    de_language_fn_go,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-go")]
pub fn go() -> Option<Language> {
    go_lang::language()
}

#[cfg(feature = "lang-haskell")]
mod haskell_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_haskell(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_haskell() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/haskell.zlib"),
                    de_init_haskell,
                    de_language_fn_haskell,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-haskell")]
pub fn haskell() -> Option<Language> {
    haskell_lang::language()
}

#[cfg(feature = "lang-java")]
mod java_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_java(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_java() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/java.zlib"),
                    de_init_java,
                    de_language_fn_java,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-java")]
pub fn java() -> Option<Language> {
    java_lang::language()
}

#[cfg(feature = "lang-javascript")]
mod javascript_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_javascript(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_javascript() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/javascript.zlib"),
                    de_init_javascript,
                    de_language_fn_javascript,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-javascript")]
pub fn javascript() -> Option<Language> {
    javascript_lang::language()
}

#[cfg(feature = "lang-kotlin")]
mod kotlin_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_kotlin(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_kotlin() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/kotlin.zlib"),
                    de_init_kotlin,
                    de_language_fn_kotlin,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-kotlin")]
pub fn kotlin() -> Option<Language> {
    kotlin_lang::language()
}

#[cfg(feature = "lang-lua")]
mod lua_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_lua(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_lua() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/lua.zlib"),
                    de_init_lua,
                    de_language_fn_lua,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-lua")]
pub fn lua() -> Option<Language> {
    lua_lang::language()
}

#[cfg(feature = "lang-php")]
mod php_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_php(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_php() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/php.zlib"),
                    de_init_php,
                    de_language_fn_php,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-php")]
pub fn php() -> Option<Language> {
    php_lang::language()
}

#[cfg(feature = "lang-powershell")]
mod powershell_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_powershell(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_powershell() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/powershell.zlib"),
                    de_init_powershell,
                    de_language_fn_powershell,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-powershell")]
pub fn powershell() -> Option<Language> {
    powershell_lang::language()
}

#[cfg(feature = "lang-python")]
mod python_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_python(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_python() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/python.zlib"),
                    de_init_python,
                    de_language_fn_python,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-python")]
pub fn python() -> Option<Language> {
    python_lang::language()
}

#[cfg(feature = "lang-ruby")]
mod ruby_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_ruby(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_ruby() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/ruby.zlib"),
                    de_init_ruby,
                    de_language_fn_ruby,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-ruby")]
pub fn ruby() -> Option<Language> {
    ruby_lang::language()
}

#[cfg(feature = "lang-rust")]
mod rust_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_rust(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_rust() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/rust.zlib"),
                    de_init_rust,
                    de_language_fn_rust,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-rust")]
pub fn rust() -> Option<Language> {
    rust_lang::language()
}

#[cfg(feature = "lang-scala")]
mod scala_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_scala(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_scala() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/scala.zlib"),
                    de_init_scala,
                    de_language_fn_scala,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-scala")]
pub fn scala() -> Option<Language> {
    scala_lang::language()
}

#[cfg(feature = "lang-sql")]
mod sql_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_sql(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_sql() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/sql.zlib"),
                    de_init_sql,
                    de_language_fn_sql,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-sql")]
pub fn sql() -> Option<Language> {
    sql_lang::language()
}

#[cfg(feature = "lang-swift")]
mod swift_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_swift(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_swift() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/swift.zlib"),
                    de_init_swift,
                    de_language_fn_swift,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-swift")]
pub fn swift() -> Option<Language> {
    swift_lang::language()
}

#[cfg(feature = "lang-typescript")]
mod typescript_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_typescript(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_typescript() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/typescript.zlib"),
                    de_init_typescript,
                    de_language_fn_typescript,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-typescript")]
pub fn typescript() -> Option<Language> {
    typescript_lang::language()
}

#[cfg(feature = "lang-typescript")]
mod tsx_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_tsx(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_tsx() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/tsx.zlib"),
                    de_init_tsx,
                    de_language_fn_tsx,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-typescript")]
pub fn tsx() -> Option<Language> {
    tsx_lang::language()
}

#[cfg(feature = "lang-zig")]
mod zig_lang {
    use super::{Language, OnceLock, load_language};
    unsafe extern "C" {
        fn de_init_zig(blob: *const u8, len: usize) -> i32;
        fn de_language_fn_zig() -> *const ();
    }
    static CACHE: OnceLock<Option<Language>> = OnceLock::new();
    pub fn language() -> Option<Language> {
        CACHE
            .get_or_init(|| {
                load_language(
                    include_bytes!("../blobs/zig.zlib"),
                    de_init_zig,
                    de_language_fn_zig,
                )
            })
            .clone()
    }
}
#[cfg(feature = "lang-zig")]
pub fn zig() -> Option<Language> {
    zig_lang::language()
}

#[cfg(test)]
mod tests {
    #[test]
    fn loads_enabled_languages() {
        #[allow(unused_mut)]
        let mut names: Vec<&str> = Vec::new();
        #[cfg(feature = "lang-bash")]
        if let Some(language) = super::bash() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("bash");
        } else {
            panic!("failed to load bash");
        }
        #[cfg(feature = "lang-c")]
        if let Some(language) = super::c() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("c");
        } else {
            panic!("failed to load c");
        }
        #[cfg(feature = "lang-c-sharp")]
        if let Some(language) = super::c_sharp() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("c-sharp");
        } else {
            panic!("failed to load c-sharp");
        }
        #[cfg(feature = "lang-cpp")]
        if let Some(language) = super::cpp() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("cpp");
        } else {
            panic!("failed to load cpp");
        }
        #[cfg(feature = "lang-dart")]
        if let Some(language) = super::dart() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("dart");
        } else {
            panic!("failed to load dart");
        }
        #[cfg(feature = "lang-elixir")]
        if let Some(language) = super::elixir() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("elixir");
        } else {
            panic!("failed to load elixir");
        }
        #[cfg(feature = "lang-go")]
        if let Some(language) = super::go() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("go");
        } else {
            panic!("failed to load go");
        }
        #[cfg(feature = "lang-haskell")]
        if let Some(language) = super::haskell() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("haskell");
        } else {
            panic!("failed to load haskell");
        }
        #[cfg(feature = "lang-java")]
        if let Some(language) = super::java() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("java");
        } else {
            panic!("failed to load java");
        }
        #[cfg(feature = "lang-javascript")]
        if let Some(language) = super::javascript() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("javascript");
        } else {
            panic!("failed to load javascript");
        }
        #[cfg(feature = "lang-kotlin")]
        if let Some(language) = super::kotlin() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("kotlin");
        } else {
            panic!("failed to load kotlin");
        }
        #[cfg(feature = "lang-lua")]
        if let Some(language) = super::lua() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("lua");
        } else {
            panic!("failed to load lua");
        }
        #[cfg(feature = "lang-php")]
        if let Some(language) = super::php() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("php");
        } else {
            panic!("failed to load php");
        }
        #[cfg(feature = "lang-powershell")]
        if let Some(language) = super::powershell() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("powershell");
        } else {
            panic!("failed to load powershell");
        }
        #[cfg(feature = "lang-python")]
        if let Some(language) = super::python() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("python");
        } else {
            panic!("failed to load python");
        }
        #[cfg(feature = "lang-ruby")]
        if let Some(language) = super::ruby() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("ruby");
        } else {
            panic!("failed to load ruby");
        }
        #[cfg(feature = "lang-rust")]
        if let Some(language) = super::rust() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("rust");
        } else {
            panic!("failed to load rust");
        }
        #[cfg(feature = "lang-scala")]
        if let Some(language) = super::scala() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("scala");
        } else {
            panic!("failed to load scala");
        }
        #[cfg(feature = "lang-sql")]
        if let Some(language) = super::sql() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("sql");
        } else {
            panic!("failed to load sql");
        }
        #[cfg(feature = "lang-swift")]
        if let Some(language) = super::swift() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("swift");
        } else {
            panic!("failed to load swift");
        }
        #[cfg(feature = "lang-typescript")]
        if let Some(language) = super::typescript() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("typescript");
        } else {
            panic!("failed to load typescript");
        }
        #[cfg(feature = "lang-typescript")]
        if let Some(language) = super::tsx() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("tsx");
        } else {
            panic!("failed to load tsx");
        }
        #[cfg(feature = "lang-zig")]
        if let Some(language) = super::zig() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).expect("language accepted");
            names.push("zig");
        } else {
            panic!("failed to load zig");
        }
        let _ = names;
    }
}
