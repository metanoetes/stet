//! Multi-language symbol and reference extraction for Plane 3 (`stet-code`).
//!
//! Supported languages (zero JVM):
//! - Native `tree-sitter` C grammars: Rust, Python, TypeScript/TSX, JavaScript/JSX, Go, C, C++, Java
//! - Pure-Rust S-expression extractor: Clojure (`.clj`/`.cljs`/`.cljc`/`.bb`), Common Lisp
//!   (`.lisp`/`.cl`/`.lsp`), Scheme/Racket (`.scm`/`.rkt`), Emacs Lisp (`.el`).

pub mod lisp;
pub mod treesitter;

use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Rust,
    Python,
    TypeScript,
    Tsx,
    JavaScript,
    Go,
    C,
    Cpp,
    Java,
    Clojure,
    Lisp,
}

impl Language {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::JavaScript => "javascript",
            Self::Go => "go",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Java => "java",
            Self::Clojure => "clojure",
            Self::Lisp => "lisp",
        }
    }

    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "rs" => Some(Self::Rust),
            "py" | "pyi" => Some(Self::Python),
            "ts" | "mts" | "cts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "js" | "mjs" | "cjs" | "jsx" => Some(Self::JavaScript),
            "go" => Some(Self::Go),
            "c" | "h" => Some(Self::C),
            "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "ipp" => Some(Self::Cpp),
            "java" => Some(Self::Java),
            "clj" | "cljs" | "cljc" | "bb" => Some(Self::Clojure),
            "lisp" | "cl" | "lsp" | "scm" | "rkt" | "el" => Some(Self::Lisp),
            _ => None,
        }
    }

    pub fn detect(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        Self::from_extension(ext)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Fn,
    Method,
    Struct,
    Enum,
    Trait,
    Impl,
    Class,
    Interface,
    Type,
    Const,
    Module,
    Macro,
    Protocol,
    Record,
}

impl SymbolKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fn => "fn",
            Self::Method => "method",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Impl => "impl",
            Self::Class => "class",
            Self::Interface => "interface",
            Self::Type => "type",
            Self::Const => "const",
            Self::Module => "module",
            Self::Macro => "macro",
            Self::Protocol => "protocol",
            Self::Record => "record",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fn" | "function" => Some(Self::Fn),
            "method" => Some(Self::Method),
            "struct" => Some(Self::Struct),
            "enum" => Some(Self::Enum),
            "trait" => Some(Self::Trait),
            "impl" => Some(Self::Impl),
            "class" => Some(Self::Class),
            "interface" => Some(Self::Interface),
            "type" => Some(Self::Type),
            "const" | "constant" | "var" => Some(Self::Const),
            "module" | "mod" | "ns" | "namespace" => Some(Self::Module),
            "macro" => Some(Self::Macro),
            "protocol" => Some(Self::Protocol),
            "record" => Some(Self::Record),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefKind {
    Call,
    Import,
    TypeRef,
    Impl,
    Export,
}

impl RefKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Call => "call",
            Self::Import => "import",
            Self::TypeRef => "type_ref",
            Self::Impl => "impl",
            Self::Export => "export",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "call" => Some(Self::Call),
            "import" => Some(Self::Import),
            "type_ref" => Some(Self::TypeRef),
            "impl" => Some(Self::Impl),
            "export" => Some(Self::Export),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExtractedSymbol {
    pub id: String,
    pub file_path: String,
    pub name: String,
    pub qualified_name: String,
    pub kind: SymbolKind,
    pub parent_id: Option<String>,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
    pub doc_comment: String,
    pub body_snippet: String,
    pub body_hash: String,
}

#[derive(Clone, Debug)]
pub struct ExtractedRef {
    pub file_path: String,
    pub source_symbol_id: Option<String>,
    pub target_name: String,
    pub line: usize,
    pub col: usize,
    pub kind: RefKind,
}

#[derive(Clone, Debug, Default)]
pub struct ExtractedFile {
    pub symbols: Vec<ExtractedSymbol>,
    pub refs: Vec<ExtractedRef>,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn make_symbol_id(
    file_path: &str,
    qualified_name: &str,
    kind: SymbolKind,
    ordinal: usize,
) -> String {
    let raw = format!(
        "{file_path}\0{qualified_name}\0{}\0{ordinal}",
        kind.as_str()
    );
    sha256_hex(raw.as_bytes())[..32].to_owned()
}

pub fn slice_lines(source: &str, start_line_1: usize, end_line_1: usize) -> String {
    let start = start_line_1.saturating_sub(1);
    let end = end_line_1.max(start_line_1);
    source
        .lines()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Split an identifier or qualified name into both its raw form and component tokens across
/// `camelCase`, `PascalCase`, `snake_case`, `kebab-case`, `::`, `.`, and `/`.
pub fn split_identifier_tokens(input: &str) -> String {
    let mut out = Vec::new();
    let trimmed = input.trim();
    if !trimmed.is_empty() {
        out.push(trimmed.to_owned());
    }
    let mut buf = String::new();
    let chars: Vec<char> = trimmed.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        let is_sep = !ch.is_alphanumeric();
        if is_sep {
            if !buf.is_empty() {
                out.push(buf.to_ascii_lowercase());
                buf.clear();
            }
            continue;
        }
        let prev = idx.checked_sub(1).and_then(|p| chars.get(p).copied());
        let next = chars.get(idx + 1).copied();
        let camel_boundary = prev
            .is_some_and(|p| p.is_ascii_lowercase() && ch.is_ascii_uppercase())
            || (prev.is_some_and(|p| p.is_ascii_uppercase())
                && ch.is_ascii_uppercase()
                && next.is_some_and(|n| n.is_ascii_lowercase()));
        if camel_boundary && !buf.is_empty() {
            out.push(buf.to_ascii_lowercase());
            buf.clear();
        }
        buf.push(ch);
    }
    if !buf.is_empty() {
        out.push(buf.to_ascii_lowercase());
    }
    // Preserve order while deduplicating exact repeats.
    let mut dedup = Vec::with_capacity(out.len());
    let mut seen = std::collections::HashSet::new();
    for tok in out {
        if seen.insert(tok.clone()) {
            dedup.push(tok);
        }
    }
    dedup.join(" ")
}

/// Extract all symbols and references from `source` for `lang`.
pub fn extract_file(lang: Language, file_path: &str, source: &str) -> ExtractedFile {
    match lang {
        Language::Clojure | Language::Lisp => lisp::extract_lisp(file_path, source),
        other => treesitter::extract_treesitter(other, file_path, source),
    }
}
