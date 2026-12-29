//! Pure-Rust S-expression parser & symbol/ref extractor for Clojure and Lisp dialects
//! (`.clj`, `.cljs`, `.cljc`, `.bb`, `.lisp`, `.cl`, `.lsp`, `.scm`, `.rkt`, `.el`).
//!
//! Zero JVM dependency and zero third-party C grammar ABI fragility. Handles:
//! - `;` line comments, `#| ... |#` nested block comments, `#_` reader discard forms,
//!   quoted strings (`"..."`), regex literals (`#"..."`), metadata (`^...`), and character literals.
//! - Clojure forms: `ns` (`:require`, `:import`), `defn`, `defn-`, `def`, `defonce`, `defmacro`,
//!   `defprotocol`, `defrecord`, `deftype`, `defmulti`, `defmethod`, `definterface`.
//! - Common Lisp / Scheme / Elisp forms: `defpackage`, `in-package`, `defun`, `defmacro`, `defvar`,
//!   `defparameter`, `defconstant`, `defstruct`, `defclass`, `defgeneric`, `defmethod`, `define`,
//!   `define-syntax`, `require`, `provide`.
//! - Call references (`call`) for list-head symbols plus Clojure–Java interop calls (`.methodName`,
//!   `ClassName/staticMethod`, `ClassName.`).

use super::{
    make_symbol_id, sha256_hex, slice_lines, ExtractedFile, ExtractedRef, ExtractedSymbol, RefKind,
    SymbolKind,
};

#[derive(Clone, Debug)]
enum FormKind {
    List(Vec<Form>),
    Vector(Vec<Form>),
    Map(Vec<Form>),
    Set(Vec<Form>),
    Atom(String),
    StringLit(String),
}

#[derive(Clone, Debug)]
struct Form {
    kind: FormKind,
    start_line: usize,
    end_line: usize,
    start_col: usize,
}

struct Lexer<'a> {
    bytes: &'a [u8],
    src: &'a str,
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            src,
            pos: 0,
            line: 1,
            col: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 0;
        } else {
            self.col += 1;
        }
        Some(b)
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(b) = self.peek() {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b',') {
                    self.advance();
                } else {
                    break;
                }
            }
            if self.peek() == Some(b';') {
                while let Some(b) = self.advance() {
                    if b == b'\n' {
                        break;
                    }
                }
                continue;
            }
            // Common Lisp / Scheme `#| ... |#` nested block comment.
            if self.peek() == Some(b'#') && self.peek_at(1) == Some(b'|') {
                self.advance();
                self.advance();
                let mut depth = 1usize;
                while depth > 0 && self.pos < self.bytes.len() {
                    if self.peek() == Some(b'#') && self.peek_at(1) == Some(b'|') {
                        self.advance();
                        self.advance();
                        depth += 1;
                    } else if self.peek() == Some(b'|') && self.peek_at(1) == Some(b'#') {
                        self.advance();
                        self.advance();
                        depth -= 1;
                    } else {
                        self.advance();
                    }
                }
                continue;
            }
            break;
        }
    }

    fn read_string(&mut self) -> Form {
        let start_line = self.line;
        let start_col = self.col;
        self.advance(); // opening '"'
        let content_start = self.pos;
        while let Some(b) = self.advance() {
            if b == b'\\' {
                let _ = self.advance();
            } else if b == b'"' {
                let raw = &self.src[content_start..self.pos.saturating_sub(1)];
                return Form {
                    kind: FormKind::StringLit(raw.to_owned()),
                    start_line,
                    end_line: self.line,
                    start_col,
                };
            }
        }
        let raw = &self.src[content_start..self.pos];
        Form {
            kind: FormKind::StringLit(raw.to_owned()),
            start_line,
            end_line: self.line,
            start_col,
        }
    }

    fn read_atom(&mut self) -> Form {
        let start_line = self.line;
        let start_col = self.col;
        let start_pos = self.pos;
        while let Some(b) = self.peek() {
            if matches!(
                b,
                b' ' | b'\t'
                    | b'\r'
                    | b'\n'
                    | b','
                    | b'('
                    | b')'
                    | b'['
                    | b']'
                    | b'{'
                    | b'}'
                    | b'"'
                    | b';'
            ) {
                break;
            }
            if b == b'\\' {
                self.advance();
                let _ = self.advance();
            } else {
                self.advance();
            }
        }
        let text = self.src[start_pos..self.pos].to_owned();
        Form {
            kind: FormKind::Atom(text),
            start_line,
            end_line: self.line,
            start_col,
        }
    }

    fn read_delimited(&mut self, close: u8) -> (Vec<Form>, usize) {
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            match self.peek() {
                None => break,
                Some(b) if b == close => {
                    self.advance();
                    break;
                }
                Some(b')' | b']' | b'}') => {
                    // Mismatched closer: stop cleanly without hanging.
                    self.advance();
                    break;
                }
                _ => {
                    if let Some(f) = self.read_form() {
                        items.push(f);
                    }
                }
            }
        }
        (items, self.line)
    }

    fn read_form(&mut self) -> Option<Form> {
        self.skip_ws_and_comments();
        let b = self.peek()?;
        let start_line = self.line;
        let start_col = self.col;
        match b {
            b'(' => {
                self.advance();
                let (items, end_line) = self.read_delimited(b')');
                Some(Form {
                    kind: FormKind::List(items),
                    start_line,
                    end_line,
                    start_col,
                })
            }
            b'[' => {
                self.advance();
                let (items, end_line) = self.read_delimited(b']');
                Some(Form {
                    kind: FormKind::Vector(items),
                    start_line,
                    end_line,
                    start_col,
                })
            }
            b'{' => {
                self.advance();
                let (items, end_line) = self.read_delimited(b'}');
                Some(Form {
                    kind: FormKind::Map(items),
                    start_line,
                    end_line,
                    start_col,
                })
            }
            b'"' => Some(self.read_string()),
            // Reader prefixes: quote, syntax-quote, unquote, deref, metadata.
            b'\'' | b'`' | b'@' | b'~' => {
                self.advance();
                if b == b'~' && self.peek() == Some(b'@') {
                    self.advance();
                }
                self.read_form()
            }
            b'^' => {
                self.advance();
                let _meta = self.read_form();
                self.read_form()
            }
            b'#' => {
                match self.peek_at(1) {
                    // `#_` reader discard: drop next form completely.
                    Some(b'_') => {
                        self.advance();
                        self.advance();
                        let _discarded = self.read_form();
                        self.read_form()
                    }
                    // `#{ ... }` Clojure set literal.
                    Some(b'{') => {
                        self.advance();
                        self.advance();
                        let (items, end_line) = self.read_delimited(b'}');
                        Some(Form {
                            kind: FormKind::Set(items),
                            start_line,
                            end_line,
                            start_col,
                        })
                    }
                    // `#"..."` Clojure regex literal.
                    Some(b'"') => {
                        self.advance();
                        Some(self.read_string())
                    }
                    // `#(...)` Clojure anonymous function literal.
                    Some(b'(') => {
                        self.advance();
                        self.advance();
                        let (items, end_line) = self.read_delimited(b')');
                        Some(Form {
                            kind: FormKind::List(items),
                            start_line,
                            end_line,
                            start_col,
                        })
                    }
                    // `#'var` var-quote or `#?` reader conditional or `#\x` char literal.
                    Some(b'\'') => {
                        self.advance();
                        self.advance();
                        self.read_form()
                    }
                    _ => Some(self.read_atom()),
                }
            }
            b')' | b']' | b'}' => {
                self.advance();
                self.read_form()
            }
            _ => Some(self.read_atom()),
        }
    }

    fn read_all(&mut self) -> Vec<Form> {
        let mut forms = Vec::new();
        while let Some(form) = self.read_form() {
            forms.push(form);
        }
        forms
    }
}

fn atom_str(form: &Form) -> Option<&str> {
    match &form.kind {
        FormKind::Atom(s) => Some(s.as_str()),
        _ => None,
    }
}

fn string_lit_str(form: &Form) -> Option<&str> {
    match &form.kind {
        FormKind::StringLit(s) => Some(s.as_str()),
        _ => None,
    }
}

fn is_special_or_control_head(head: &str) -> bool {
    matches!(
        head,
        "let"
            | "let*"
            | "letfn"
            | "if"
            | "if-let"
            | "if-not"
            | "when"
            | "when-let"
            | "when-not"
            | "cond"
            | "condp"
            | "case"
            | "do"
            | "fn"
            | "fn*"
            | "lambda"
            | "loop"
            | "recur"
            | "try"
            | "catch"
            | "finally"
            | "throw"
            | "quote"
            | "var"
            | "set!"
            | "setq"
            | "setf"
            | "progn"
            | "begin"
            | "and"
            | "or"
            | "not"
            | "for"
            | "doseq"
            | "dotimes"
            | "while"
            | "binding"
            | "with-open"
            | "ns"
            | "defn"
            | "defn-"
            | "def"
            | "defonce"
            | "defmacro"
            | "defprotocol"
            | "defrecord"
            | "deftype"
            | "defmulti"
            | "defmethod"
            | "definterface"
            | "defun"
            | "defvar"
            | "defparameter"
            | "defconstant"
            | "defstruct"
            | "defclass"
            | "defgeneric"
            | "defpackage"
            | "in-package"
            | "define"
            | "define-syntax"
            | "require"
            | "provide"
            | "import"
            | "use"
    )
}

fn extract_ns_imports(
    items: &[Form],
    file_path: &str,
    enclosing_sym: Option<&str>,
    refs: &mut Vec<ExtractedRef>,
) {
    for clause in items.iter().skip(2) {
        let FormKind::List(sub) = &clause.kind else {
            continue;
        };
        let Some(tag) = sub.first().and_then(atom_str) else {
            continue;
        };
        if !matches!(tag, ":require" | ":import" | ":use" | ":refer-clojure") {
            continue;
        }
        for spec in sub.iter().skip(1) {
            match &spec.kind {
                FormKind::Atom(name) if !name.starts_with(':') => {
                    refs.push(ExtractedRef {
                        file_path: file_path.to_owned(),
                        source_symbol_id: enclosing_sym.map(str::to_owned),
                        target_name: name.clone(),
                        line: spec.start_line,
                        col: spec.start_col,
                        kind: RefKind::Import,
                    });
                }
                FormKind::Vector(v) | FormKind::List(v) => {
                    if let Some(pkg) = v.first().and_then(atom_str) {
                        if tag == ":import" && v.len() > 1 {
                            for cls in v.iter().skip(1) {
                                if let Some(cname) = atom_str(cls) {
                                    refs.push(ExtractedRef {
                                        file_path: file_path.to_owned(),
                                        source_symbol_id: enclosing_sym.map(str::to_owned),
                                        target_name: format!("{pkg}.{cname}"),
                                        line: cls.start_line,
                                        col: cls.start_col,
                                        kind: RefKind::Import,
                                    });
                                    refs.push(ExtractedRef {
                                        file_path: file_path.to_owned(),
                                        source_symbol_id: enclosing_sym.map(str::to_owned),
                                        target_name: cname.to_owned(),
                                        line: cls.start_line,
                                        col: cls.start_col,
                                        kind: RefKind::TypeRef,
                                    });
                                }
                            }
                        } else if !pkg.starts_with(':') {
                            refs.push(ExtractedRef {
                                file_path: file_path.to_owned(),
                                source_symbol_id: enclosing_sym.map(str::to_owned),
                                target_name: pkg.to_owned(),
                                line: spec.start_line,
                                col: spec.start_col,
                                kind: RefKind::Import,
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn collect_refs_in_form(
    form: &Form,
    file_path: &str,
    enclosing_sym: Option<&str>,
    refs: &mut Vec<ExtractedRef>,
) {
    match &form.kind {
        FormKind::List(items) => {
            if let Some(head_form) = items.first() {
                if let Some(head) = atom_str(head_form) {
                    if head == "require" || head == "use" || head == "import" {
                        for arg in items.iter().skip(1) {
                            if let Some(target) = atom_str(arg).or_else(|| string_lit_str(arg)) {
                                if !target.starts_with(':') {
                                    refs.push(ExtractedRef {
                                        file_path: file_path.to_owned(),
                                        source_symbol_id: enclosing_sym.map(str::to_owned),
                                        target_name: target.to_owned(),
                                        line: arg.start_line,
                                        col: arg.start_col,
                                        kind: RefKind::Import,
                                    });
                                }
                            }
                        }
                    } else if !head.starts_with(':')
                        && !head.chars().all(|c| c.is_ascii_digit() || c == '.')
                        && !is_special_or_control_head(head)
                    {
                        // Normalize Clojure/Java interop heads:
                        // `.methodName` -> `methodName`
                        // `ClassName.`  -> `ClassName` (constructor)
                        // `ns/fn` or `Class/staticMethod` -> `fn` / `staticMethod`
                        let target = if let Some(m) = head.strip_prefix('.') {
                            m.trim_start_matches('-')
                        } else if let Some(cls) = head.strip_suffix('.') {
                            cls
                        } else if let Some((_, member)) = head.rsplit_once('/') {
                            member
                        } else {
                            head
                        };
                        if !target.is_empty() {
                            refs.push(ExtractedRef {
                                file_path: file_path.to_owned(),
                                source_symbol_id: enclosing_sym.map(str::to_owned),
                                target_name: target.to_owned(),
                                line: head_form.start_line,
                                col: head_form.start_col,
                                kind: RefKind::Call,
                            });
                        }
                    }
                }
            }
            for item in items.iter().skip(1) {
                collect_refs_in_form(item, file_path, enclosing_sym, refs);
            }
        }
        FormKind::Vector(items) | FormKind::Map(items) | FormKind::Set(items) => {
            for item in items {
                collect_refs_in_form(item, file_path, enclosing_sym, refs);
            }
        }
        FormKind::Atom(_) | FormKind::StringLit(_) => {}
    }
}

/// Extract symbols and call/import references from a Clojure or Lisp source file.
pub fn extract_lisp(file_path: &str, source: &str) -> ExtractedFile {
    let mut lexer = Lexer::new(source);
    let forms = lexer.read_all();
    let mut symbols = Vec::new();
    let mut refs = Vec::new();
    let mut active_ns: Option<String> = None;
    let mut ordinal_map: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();

    for form in &forms {
        let FormKind::List(items) = &form.kind else {
            collect_refs_in_form(form, file_path, None, &mut refs);
            continue;
        };
        let Some(head) = items.first().and_then(atom_str) else {
            collect_refs_in_form(form, file_path, None, &mut refs);
            continue;
        };

        let def_kind: Option<SymbolKind> = match head {
            "ns" | "defpackage" | "in-package" => Some(SymbolKind::Module),
            "defn" | "defn-" | "defun" | "defmulti" => Some(SymbolKind::Fn),
            "defmethod" | "defgeneric" => Some(SymbolKind::Method),
            "defmacro" | "define-syntax" => Some(SymbolKind::Macro),
            "defprotocol" | "definterface" => Some(SymbolKind::Protocol),
            "defrecord" | "deftype" => Some(SymbolKind::Record),
            "defstruct" => Some(SymbolKind::Struct),
            "defclass" => Some(SymbolKind::Class),
            "def" | "defonce" | "defvar" | "defparameter" | "defconstant" => {
                Some(SymbolKind::Const)
            }
            "define" => {
                // Scheme `(define (name args...) body)` vs `(define name val)`.
                match items.get(1).map(|f| &f.kind) {
                    Some(FormKind::List(_)) => Some(SymbolKind::Fn),
                    _ => Some(SymbolKind::Const),
                }
            }
            _ => None,
        };

        let Some(kind) = def_kind else {
            collect_refs_in_form(form, file_path, None, &mut refs);
            continue;
        };

        // Extract symbol name (handling Scheme `(define (foo x) ...)`).
        let name: Option<String> = match items.get(1) {
            Some(Form {
                kind: FormKind::Atom(n),
                ..
            }) => Some(n.trim_start_matches(':').to_owned()),
            Some(Form {
                kind: FormKind::List(sig),
                ..
            }) if head == "define" => sig.first().and_then(atom_str).map(str::to_owned),
            Some(Form {
                kind: FormKind::StringLit(s),
                ..
            }) if matches!(head, "defpackage" | "in-package") => Some(s.clone()),
            _ => None,
        };
        let Some(name) = name.filter(|s| !s.is_empty()) else {
            collect_refs_in_form(form, file_path, None, &mut refs);
            continue;
        };

        if kind == SymbolKind::Module {
            active_ns = Some(name.clone());
        }

        let qualified_name = if kind == SymbolKind::Module {
            name.clone()
        } else if let Some(ref ns) = active_ns {
            format!("{ns}/{name}")
        } else {
            name.clone()
        };

        // Extract docstring if present at position 2 (Clojure `(defn foo "doc" [args] ...)`)
        // or position 3 (CL `(defun foo (args) "doc" ...)`).
        let doc_comment = items
            .get(2)
            .and_then(string_lit_str)
            .or_else(|| items.get(3).and_then(string_lit_str))
            .unwrap_or("")
            .trim()
            .to_owned();

        let body_text = slice_lines(source, form.start_line, form.end_line);
        let signature = body_text
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(240)
            .collect::<String>();
        let body_hash = sha256_hex(body_text.as_bytes());
        let ord_key = format!("{qualified_name}:{}", kind.as_str());
        let ord = *ordinal_map
            .entry(ord_key)
            .and_modify(|c| *c += 1)
            .or_insert(0);
        let sym_id = make_symbol_id(file_path, &qualified_name, kind, ord);

        symbols.push(ExtractedSymbol {
            id: sym_id.clone(),
            file_path: file_path.to_owned(),
            name: name.clone(),
            qualified_name: qualified_name.clone(),
            kind,
            parent_id: None,
            start_line: form.start_line,
            end_line: form.end_line,
            signature,
            doc_comment,
            body_snippet: body_text.chars().take(1_500).collect(),
            body_hash,
        });

        // For `defprotocol` / `definterface`, also emit nested method declarations.
        if kind == SymbolKind::Protocol {
            for mform in items.iter().skip(2) {
                if let FormKind::List(mitems) = &mform.kind {
                    if let Some(mname) = mitems.first().and_then(atom_str) {
                        if !mname.starts_with(':') {
                            let mq = format!("{qualified_name}/{mname}");
                            let mbody = slice_lines(source, mform.start_line, mform.end_line);
                            let mord_key = format!("{mq}:method");
                            let mord = *ordinal_map
                                .entry(mord_key)
                                .and_modify(|c| *c += 1)
                                .or_insert(0);
                            symbols.push(ExtractedSymbol {
                                id: make_symbol_id(file_path, &mq, SymbolKind::Method, mord),
                                file_path: file_path.to_owned(),
                                name: mname.to_owned(),
                                qualified_name: mq,
                                kind: SymbolKind::Method,
                                parent_id: Some(sym_id.clone()),
                                start_line: mform.start_line,
                                end_line: mform.end_line,
                                signature: mbody
                                    .lines()
                                    .next()
                                    .unwrap_or("")
                                    .trim()
                                    .chars()
                                    .take(240)
                                    .collect(),
                                doc_comment: mitems
                                    .last()
                                    .and_then(string_lit_str)
                                    .unwrap_or("")
                                    .trim()
                                    .to_owned(),
                                body_snippet: mbody.chars().take(500).collect(),
                                body_hash: sha256_hex(mbody.as_bytes()),
                            });
                        }
                    }
                }
            }
        }

        if head == "ns" {
            extract_ns_imports(items, file_path, Some(&sym_id), &mut refs);
        } else {
            for body_form in items.iter().skip(2) {
                collect_refs_in_form(body_form, file_path, Some(&sym_id), &mut refs);
            }
        }
    }

    ExtractedFile { symbols, refs }
}
