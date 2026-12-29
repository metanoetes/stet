//! Native `tree-sitter` C-grammar symbol and reference extractor for:
//! Rust, Python, TypeScript/TSX, JavaScript/JSX, Go, C, C++, and Java.

use std::collections::HashMap;

use tree_sitter::{Node, Parser};

use super::{
    make_symbol_id, sha256_hex, slice_lines, ExtractedFile, ExtractedRef, ExtractedSymbol,
    Language, RefKind, SymbolKind,
};

fn ts_language(lang: Language) -> Option<tree_sitter::Language> {
    match lang {
        Language::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
        Language::Python => Some(tree_sitter_python::LANGUAGE.into()),
        Language::TypeScript => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
        Language::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
        Language::JavaScript => Some(tree_sitter_javascript::LANGUAGE.into()),
        Language::Go => Some(tree_sitter_go::LANGUAGE.into()),
        Language::C => Some(tree_sitter_c::LANGUAGE.into()),
        Language::Cpp => Some(tree_sitter_cpp::LANGUAGE.into()),
        Language::Java => Some(tree_sitter_java::LANGUAGE.into()),
        Language::Clojure | Language::Lisp => None,
    }
}

fn node_text<'a>(node: Node<'_>, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("").trim()
}

fn first_line_signature(text: &str) -> String {
    let mut sig = String::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if !sig.is_empty() {
            sig.push(' ');
        }
        sig.push_str(t);
        if sig.contains('{') || sig.contains(':') || sig.len() >= 180 {
            break;
        }
    }
    let cleaned = sig
        .split('{')
        .next()
        .unwrap_or(&sig)
        .trim()
        .chars()
        .take(240)
        .collect::<String>();
    cleaned
}

fn preceding_doc_comment(node: Node<'_>, src: &[u8]) -> String {
    let mut lines = Vec::new();
    let mut cur = node.prev_sibling();
    while let Some(sib) = cur {
        let k = sib.kind();
        if matches!(
            k,
            "line_comment" | "block_comment" | "comment" | "doc_comment" | "attribute_item"
        ) {
            if k != "attribute_item" {
                let txt = node_text(sib, src);
                if !txt.is_empty() {
                    lines.push(txt.to_owned());
                }
            }
            cur = sib.prev_sibling();
        } else {
            break;
        }
    }
    lines.reverse();
    lines.join("\n").chars().take(1_000).collect()
}

fn python_docstring(node: Node<'_>, src: &[u8]) -> String {
    let Some(body) = node.child_by_field_name("body") else {
        return String::new();
    };
    let mut cursor = body.walk();
    if let Some(child) = body.named_children(&mut cursor).next() {
        if child.kind() == "expression_statement" {
            if let Some(first) = child.named_child(0) {
                if first.kind() == "string" {
                    return node_text(first, src)
                        .trim_matches(|c| c == '"' || c == '\'')
                        .trim()
                        .chars()
                        .take(1_000)
                        .collect();
                }
            }
        }
    }
    String::new()
}

fn extract_c_declarator_name<'a>(node: Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    match node.kind() {
        "identifier" | "field_identifier" | "type_identifier" | "operator_name" => {
            let t = node_text(node, src);
            (!t.is_empty()).then_some(t)
        }
        "qualified_identifier" | "scoped_identifier" => node
            .child_by_field_name("name")
            .and_then(|n| extract_c_declarator_name(n, src))
            .or_else(|| {
                let t = node_text(node, src);
                t.rsplit("::").next().filter(|s| !s.is_empty())
            }),
        "function_declarator"
        | "pointer_declarator"
        | "reference_declarator"
        | "parenthesized_declarator"
        | "init_declarator" => node
            .child_by_field_name("declarator")
            .and_then(|d| extract_c_declarator_name(d, src)),
        _ => {
            let mut cur = node.walk();
            for ch in node.named_children(&mut cur) {
                if let Some(found) = extract_c_declarator_name(ch, src) {
                    return Some(found);
                }
            }
            None
        }
    }
}

fn extract_callee_name<'a>(node: Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    match node.kind() {
        "identifier" | "field_identifier" | "property_identifier" | "type_identifier" => {
            let t = node_text(node, src);
            (!t.is_empty()).then_some(t)
        }
        "scoped_identifier" | "qualified_identifier" => node
            .child_by_field_name("name")
            .and_then(|n| extract_callee_name(n, src))
            .or_else(|| {
                let t = node_text(node, src);
                t.rsplit("::").next().filter(|s| !s.is_empty())
            }),
        "field_expression" | "member_expression" | "selector_expression" | "attribute" => node
            .child_by_field_name("field")
            .or_else(|| node.child_by_field_name("property"))
            .or_else(|| node.child_by_field_name("attribute"))
            .and_then(|n| extract_callee_name(n, src)),
        "generic_function" => node
            .child_by_field_name("function")
            .and_then(|n| extract_callee_name(n, src)),
        _ => {
            let raw = node_text(node, src);
            let tail = raw.rsplit(['.', ':', '/']).next().unwrap_or("").trim();
            if !tail.is_empty()
                && tail.len() <= 128
                && tail
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
            {
                Some(tail)
            } else {
                None
            }
        }
    }
}

fn go_receiver_type_name(node: Node<'_>, src: &[u8]) -> Option<String> {
    let recv = node.child_by_field_name("receiver")?;
    let raw = node_text(recv, src);
    // `(r *MyStruct)` -> `MyStruct`
    let inner = raw.trim_matches(|c| c == '(' || c == ')').trim();
    let ty = inner.split_whitespace().last()?;
    let clean = ty.trim_start_matches('*').split('[').next()?.trim();
    (!clean.is_empty()).then(|| clean.to_owned())
}

fn rust_impl_target_name(node: Node<'_>, src: &[u8]) -> Option<String> {
    let ty = node.child_by_field_name("type")?;
    let raw = node_text(ty, src);
    let clean = raw
        .split('<')
        .next()
        .unwrap_or(raw)
        .rsplit("::")
        .next()
        .unwrap_or("")
        .trim();
    (!clean.is_empty()).then(|| clean.to_owned())
}

struct ScopeFrame {
    symbol_id: String,
    qualified_prefix: String,
    is_type_container: bool,
}

struct WalkCtx<'a> {
    lang: Language,
    file_path: &'a str,
    source: &'a str,
    bytes: &'a [u8],
    symbols: Vec<ExtractedSymbol>,
    refs: Vec<ExtractedRef>,
    ordinals: HashMap<String, usize>,
    scopes: Vec<ScopeFrame>,
}

impl<'a> WalkCtx<'a> {
    fn current_enclosing_id(&self) -> Option<String> {
        self.scopes.last().map(|s| s.symbol_id.clone())
    }

    fn current_prefix(&self) -> Option<&str> {
        self.scopes.last().map(|s| s.qualified_prefix.as_str())
    }

    fn in_type_container(&self) -> bool {
        self.scopes.iter().rev().any(|s| s.is_type_container)
    }

    fn sep(&self) -> &'static str {
        match self.lang {
            Language::Rust | Language::Cpp => "::",
            _ => ".",
        }
    }

    fn push_symbol(
        &mut self,
        node: Node<'_>,
        name: &str,
        kind: SymbolKind,
        explicit_prefix: Option<&str>,
        is_type_container: bool,
    ) -> String {
        let start_line = node.start_position().row + 1;
        let end_line = (node.end_position().row + 1).max(start_line);
        let qualified_name = if let Some(pref) = explicit_prefix {
            format!("{pref}{}{name}", self.sep())
        } else if let Some(pref) = self.current_prefix() {
            format!("{pref}{}{name}", self.sep())
        } else {
            name.to_owned()
        };
        let ord_key = format!("{qualified_name}:{}", kind.as_str());
        let ord = *self
            .ordinals
            .entry(ord_key)
            .and_modify(|c| *c += 1)
            .or_insert(0);
        let sym_id = make_symbol_id(self.file_path, &qualified_name, kind, ord);
        let body = slice_lines(self.source, start_line, end_line);
        let signature = first_line_signature(&body);
        let doc_comment = if self.lang == Language::Python {
            let ds = python_docstring(node, self.bytes);
            if ds.is_empty() {
                preceding_doc_comment(node, self.bytes)
            } else {
                ds
            }
        } else {
            preceding_doc_comment(node, self.bytes)
        };
        let body_hash = sha256_hex(body.as_bytes());
        let parent_id = self.current_enclosing_id();

        self.symbols.push(ExtractedSymbol {
            id: sym_id.clone(),
            file_path: self.file_path.to_owned(),
            name: name.to_owned(),
            qualified_name: qualified_name.clone(),
            kind,
            parent_id,
            start_line,
            end_line,
            signature,
            doc_comment,
            body_snippet: body.chars().take(1_500).collect(),
            body_hash,
        });

        self.scopes.push(ScopeFrame {
            symbol_id: sym_id.clone(),
            qualified_prefix: qualified_name,
            is_type_container,
        });
        sym_id
    }

    fn push_ref(&mut self, node: Node<'_>, target_name: &str, kind: RefKind) {
        let clean = target_name.trim();
        if clean.is_empty() || clean.len() > 256 {
            return;
        }
        self.refs.push(ExtractedRef {
            file_path: self.file_path.to_owned(),
            source_symbol_id: self.current_enclosing_id(),
            target_name: clean.to_owned(),
            line: node.start_position().row + 1,
            col: node.start_position().column,
            kind,
        });
    }

    fn walk(&mut self, node: Node<'_>) {
        let pushed_scope = self.handle_node_enter(node);

        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.walk(child);
        }

        if pushed_scope {
            self.scopes.pop();
        }
    }

    fn handle_node_enter(&mut self, node: Node<'_>) -> bool {
        let k = node.kind();
        match self.lang {
            Language::Rust => self.enter_rust(node, k),
            Language::Python => self.enter_python(node, k),
            Language::TypeScript | Language::Tsx | Language::JavaScript => {
                self.enter_ts_js(node, k)
            }
            Language::Go => self.enter_go(node, k),
            Language::C | Language::Cpp => self.enter_c_cpp(node, k),
            Language::Java => self.enter_java(node, k),
            Language::Clojure | Language::Lisp => false,
        }
    }

    fn enter_rust(&mut self, node: Node<'_>, k: &str) -> bool {
        match k {
            "function_item" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        let sk = if self.in_type_container() {
                            SymbolKind::Method
                        } else {
                            SymbolKind::Fn
                        };
                        self.push_symbol(node, name, sk, None, false);
                        return true;
                    }
                }
            }
            "struct_item" | "enum_item" | "trait_item" | "type_item" | "mod_item"
            | "macro_definition" | "const_item" | "static_item" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        let (sk, is_container) = match k {
                            "struct_item" => (SymbolKind::Struct, true),
                            "enum_item" => (SymbolKind::Enum, true),
                            "trait_item" => (SymbolKind::Trait, true),
                            "type_item" => (SymbolKind::Type, false),
                            "mod_item" => (SymbolKind::Module, false),
                            "macro_definition" => (SymbolKind::Macro, false),
                            _ => (SymbolKind::Const, false),
                        };
                        self.push_symbol(node, name, sk, None, is_container);
                        return true;
                    }
                }
            }
            "impl_item" => {
                if let Some(trait_node) = node.child_by_field_name("trait") {
                    let tr = node_text(trait_node, self.bytes)
                        .split('<')
                        .next()
                        .unwrap_or("")
                        .rsplit("::")
                        .next()
                        .unwrap_or("");
                    self.push_ref(trait_node, tr, RefKind::Impl);
                }
                if let Some(target) = rust_impl_target_name(node, self.bytes) {
                    self.push_symbol(node, &target, SymbolKind::Impl, None, true);
                    return true;
                }
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if let Some(name) = extract_callee_name(func, self.bytes) {
                        self.push_ref(func, name, RefKind::Call);
                    }
                }
            }
            "macro_invocation" => {
                if let Some(m) = node.child_by_field_name("macro") {
                    if let Some(name) = extract_callee_name(m, self.bytes) {
                        self.push_ref(m, name, RefKind::Call);
                    }
                }
            }
            "use_declaration" => {
                if let Some(arg) = node.child_by_field_name("argument") {
                    let raw = node_text(arg, self.bytes);
                    self.push_ref(arg, raw, RefKind::Import);
                }
            }
            _ => {}
        }
        false
    }

    fn enter_python(&mut self, node: Node<'_>, k: &str) -> bool {
        match k {
            "class_definition" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        self.push_symbol(node, name, SymbolKind::Class, None, true);
                        return true;
                    }
                }
            }
            "function_definition" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        let sk = if self.in_type_container() {
                            SymbolKind::Method
                        } else {
                            SymbolKind::Fn
                        };
                        self.push_symbol(node, name, sk, None, false);
                        return true;
                    }
                }
            }
            "call" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if let Some(name) = extract_callee_name(func, self.bytes) {
                        self.push_ref(func, name, RefKind::Call);
                    }
                }
            }
            "import_statement" | "import_from_statement" => {
                let raw = node_text(node, self.bytes);
                if let Some(mod_node) = node.child_by_field_name("module_name") {
                    self.push_ref(mod_node, node_text(mod_node, self.bytes), RefKind::Import);
                } else {
                    self.push_ref(node, raw, RefKind::Import);
                }
            }
            _ => {}
        }
        false
    }

    fn enter_ts_js(&mut self, node: Node<'_>, k: &str) -> bool {
        match k {
            "function_declaration" | "generator_function_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        self.push_symbol(node, name, SymbolKind::Fn, None, false);
                        return true;
                    }
                }
            }
            "method_definition" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        self.push_symbol(node, name, SymbolKind::Method, None, false);
                        return true;
                    }
                }
            }
            "class_declaration" | "abstract_class_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        self.push_symbol(node, name, SymbolKind::Class, None, true);
                        return true;
                    }
                }
            }
            "interface_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        self.push_symbol(node, name, SymbolKind::Interface, None, true);
                        return true;
                    }
                }
            }
            "type_alias_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        self.push_symbol(node, name, SymbolKind::Type, None, false);
                        return true;
                    }
                }
            }
            "enum_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        self.push_symbol(node, name, SymbolKind::Enum, None, true);
                        return true;
                    }
                }
            }
            "variable_declarator" => {
                if let (Some(name_node), Some(val_node)) = (
                    node.child_by_field_name("name"),
                    node.child_by_field_name("value"),
                ) {
                    if matches!(
                        val_node.kind(),
                        "arrow_function" | "function_expression" | "function"
                    ) {
                        let name = node_text(name_node, self.bytes);
                        if !name.is_empty() && name_node.kind() == "identifier" {
                            self.push_symbol(node, name, SymbolKind::Fn, None, false);
                            return true;
                        }
                    }
                }
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if let Some(name) = extract_callee_name(func, self.bytes) {
                        self.push_ref(func, name, RefKind::Call);
                    }
                }
            }
            "new_expression" => {
                if let Some(ctor) = node.child_by_field_name("constructor") {
                    if let Some(name) = extract_callee_name(ctor, self.bytes) {
                        self.push_ref(ctor, name, RefKind::Call);
                    }
                }
            }
            "import_statement" => {
                if let Some(src_node) = node.child_by_field_name("source") {
                    let clean = node_text(src_node, self.bytes).trim_matches(['"', '\'']);
                    self.push_ref(src_node, clean, RefKind::Import);
                }
            }
            _ => {}
        }
        false
    }

    fn enter_go(&mut self, node: Node<'_>, k: &str) -> bool {
        match k {
            "function_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        self.push_symbol(node, name, SymbolKind::Fn, None, false);
                        return true;
                    }
                }
            }
            "method_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        let recv = go_receiver_type_name(node, self.bytes);
                        self.push_symbol(node, name, SymbolKind::Method, recv.as_deref(), false);
                        return true;
                    }
                }
            }
            "type_spec" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        let sk = match node.child_by_field_name("type").map(|t| t.kind()) {
                            Some("struct_type") => SymbolKind::Struct,
                            Some("interface_type") => SymbolKind::Interface,
                            _ => SymbolKind::Type,
                        };
                        self.push_symbol(
                            node,
                            name,
                            sk,
                            None,
                            matches!(sk, SymbolKind::Struct | SymbolKind::Interface),
                        );
                        return true;
                    }
                }
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if let Some(name) = extract_callee_name(func, self.bytes) {
                        self.push_ref(func, name, RefKind::Call);
                    }
                }
            }
            "import_spec" => {
                if let Some(p) = node.child_by_field_name("path") {
                    let clean = node_text(p, self.bytes).trim_matches(['"', '`']);
                    self.push_ref(p, clean, RefKind::Import);
                }
            }
            _ => {}
        }
        false
    }

    fn enter_c_cpp(&mut self, node: Node<'_>, k: &str) -> bool {
        match k {
            "function_definition" => {
                if let Some(decl) = node.child_by_field_name("declarator") {
                    if let Some(name) = extract_c_declarator_name(decl, self.bytes) {
                        let sk = if self.in_type_container() {
                            SymbolKind::Method
                        } else {
                            SymbolKind::Fn
                        };
                        self.push_symbol(node, name, sk, None, false);
                        return true;
                    }
                }
            }
            "struct_specifier" | "class_specifier" | "enum_specifier" => {
                // Only index definitions (those carrying a body), not bare forward refs.
                if node.child_by_field_name("body").is_some() {
                    if let Some(n) = node.child_by_field_name("name") {
                        let name = node_text(n, self.bytes);
                        if !name.is_empty() {
                            let sk = match k {
                                "class_specifier" => SymbolKind::Class,
                                "enum_specifier" => SymbolKind::Enum,
                                _ => SymbolKind::Struct,
                            };
                            self.push_symbol(node, name, sk, None, true);
                            return true;
                        }
                    }
                }
            }
            "namespace_definition" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        self.push_symbol(node, name, SymbolKind::Module, None, false);
                        return true;
                    }
                }
            }
            "preproc_function_def" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        self.push_symbol(node, name, SymbolKind::Macro, None, false);
                        return true;
                    }
                }
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if let Some(name) = extract_callee_name(func, self.bytes) {
                        self.push_ref(func, name, RefKind::Call);
                    }
                }
            }
            "preproc_include" => {
                if let Some(path) = node.child_by_field_name("path") {
                    let clean = node_text(path, self.bytes).trim_matches(['"', '<', '>']);
                    self.push_ref(path, clean, RefKind::Import);
                }
            }
            _ => {}
        }
        false
    }

    fn enter_java(&mut self, node: Node<'_>, k: &str) -> bool {
        match k {
            "class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        let sk = match k {
                            "interface_declaration" => SymbolKind::Interface,
                            "enum_declaration" => SymbolKind::Enum,
                            "record_declaration" => SymbolKind::Record,
                            _ => SymbolKind::Class,
                        };
                        self.push_symbol(node, name, sk, None, true);
                        return true;
                    }
                }
            }
            "method_declaration" | "constructor_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    if !name.is_empty() {
                        self.push_symbol(node, name, SymbolKind::Method, None, false);
                        return true;
                    }
                }
            }
            "method_invocation" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = node_text(n, self.bytes);
                    self.push_ref(n, name, RefKind::Call);
                }
            }
            "object_creation_expression" => {
                if let Some(t) = node.child_by_field_name("type") {
                    if let Some(name) = extract_callee_name(t, self.bytes) {
                        self.push_ref(t, name, RefKind::Call);
                    }
                }
            }
            "import_declaration" => {
                let raw = node_text(node, self.bytes)
                    .trim_start_matches("import")
                    .trim_start_matches("static")
                    .trim_end_matches(';')
                    .trim();
                self.push_ref(node, raw, RefKind::Import);
            }
            _ => {}
        }
        false
    }
}

/// Parse `source` with the native `tree-sitter` grammar for `lang` and extract symbols + refs.
pub fn extract_treesitter(lang: Language, file_path: &str, source: &str) -> ExtractedFile {
    let Some(ts_lang) = ts_language(lang) else {
        return ExtractedFile::default();
    };
    let mut parser = Parser::new();
    if parser.set_language(&ts_lang).is_err() {
        return ExtractedFile::default();
    }
    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile::default();
    };
    let mut ctx = WalkCtx {
        lang,
        file_path,
        source,
        bytes: source.as_bytes(),
        symbols: Vec::new(),
        refs: Vec::new(),
        ordinals: HashMap::new(),
        scopes: Vec::new(),
    };
    ctx.walk(tree.root_node());
    ExtractedFile {
        symbols: ctx.symbols,
        refs: ctx.refs,
    }
}
