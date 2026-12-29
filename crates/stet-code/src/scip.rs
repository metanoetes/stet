//! Phase 3 Optional SCIP (`index.scip`) Compiler-Exact Importer.
//!
//! Pure-Rust protobuf wire decoder for Sourcegraph's SCIP schema (no `protoc` build tool
//! dependency). Ingests compiler-resolved `Document`s, `SymbolInformation`, and `Occurrence`s
//! into `stet-code`'s `symbols` and `refs` tables with `source_backend = 'scip'` and
//! `confidence = 'compiler_exact'`, cleanly overriding ambiguous `tree-sitter` heuristics for
//! covered files.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::extract::{sha256_hex, split_identifier_tokens, Language, SymbolKind};
use crate::registry::{
    read_git_head, resolve_worktree_root, sqlite_bundle_size_bytes, CodeRegistry, WorktreeEntry,
};
use crate::schema::open_worktree_rw;
use crate::{now_ms, CodeError};

/// SCIP `SymbolRole.Definition` bitmask (`1 << 0`).
const SCIP_ROLE_DEFINITION: u64 = 1;
/// SCIP `SymbolRole.Import` bitmask (`1 << 1`).
const SCIP_ROLE_IMPORT: u64 = 2;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScipImportReport {
    pub worktree_root: String,
    pub documents_imported: usize,
    pub symbols_upserted: usize,
    pub exact_refs_upserted: usize,
}

#[derive(Default)]
struct ScipSymbolInfo {
    symbol: String,
    documentation: Vec<String>,
    display_name: String,
    enclosing_symbol: String,
    kind: u64,
}

#[derive(Default)]
struct ScipOccurrence {
    range: Vec<i64>, // [start_line, start_col, end_col] or [start_line, start_col, end_line, end_col]
    symbol: String,
    symbol_roles: u64,
}

#[derive(Default)]
struct ScipDocument {
    relative_path: String,
    language: String,
    occurrences: Vec<ScipOccurrence>,
    symbols: Vec<ScipSymbolInfo>,
}

// ---- Minimal protobuf wire reader (proto3) ------------------------------------------------

struct ProtoReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ProtoReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn read_varint(&mut self) -> Result<u64, CodeError> {
        let mut val = 0u64;
        let mut shift = 0u32;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            val |= u64::from(b & 0x7f) << shift;
            if (b & 0x80) == 0 {
                return Ok(val);
            }
            shift += 7;
            if shift >= 64 {
                return Err(CodeError::Scip("varint overflow in SCIP stream".into()));
            }
        }
        Err(CodeError::Scip("unexpected EOF reading varint".into()))
    }

    fn read_bytes(&mut self) -> Result<&'a [u8], CodeError> {
        let len = self.read_varint()? as usize;
        if self.pos + len > self.bytes.len() {
            return Err(CodeError::Scip(
                "length-delimited field exceeds buffer".into(),
            ));
        }
        let slice = &self.bytes[self.pos..self.pos + len];
        self.pos += len;
        Ok(slice)
    }

    fn read_string(&mut self) -> Result<String, CodeError> {
        let slice = self.read_bytes()?;
        Ok(String::from_utf8_lossy(slice).into_owned())
    }

    fn skip_field(&mut self, wire_type: u64) -> Result<(), CodeError> {
        match wire_type {
            0 => {
                let _ = self.read_varint()?;
                Ok(())
            }
            1 => {
                if self.pos + 8 > self.bytes.len() {
                    return Err(CodeError::Scip("EOF skipping 64-bit field".into()));
                }
                self.pos += 8;
                Ok(())
            }
            2 => {
                let _ = self.read_bytes()?;
                Ok(())
            }
            5 => {
                if self.pos + 4 > self.bytes.len() {
                    return Err(CodeError::Scip("EOF skipping 32-bit field".into()));
                }
                self.pos += 4;
                Ok(())
            }
            other => Err(CodeError::Scip(format!(
                "unsupported protobuf wire type {other}"
            ))),
        }
    }
}

fn parse_occurrence(bytes: &[u8]) -> Result<ScipOccurrence, CodeError> {
    let mut r = ProtoReader::new(bytes);
    let mut occ = ScipOccurrence::default();
    while !r.is_eof() {
        let tag = r.read_varint()?;
        let field = tag >> 3;
        let wire = tag & 0x07;
        match (field, wire) {
            // `repeated int32 range = 1` (packed or unpacked)
            (1, 2) => {
                let packed = r.read_bytes()?;
                let mut pr = ProtoReader::new(packed);
                while !pr.is_eof() {
                    occ.range.push(pr.read_varint()? as i64);
                }
            }
            (1, 0) => {
                occ.range.push(r.read_varint()? as i64);
            }
            (2, 2) => occ.symbol = r.read_string()?,
            (3, 0) => occ.symbol_roles = r.read_varint()?,
            _ => r.skip_field(wire)?,
        }
    }
    Ok(occ)
}

fn parse_symbol_info(bytes: &[u8]) -> Result<ScipSymbolInfo, CodeError> {
    let mut r = ProtoReader::new(bytes);
    let mut info = ScipSymbolInfo::default();
    while !r.is_eof() {
        let tag = r.read_varint()?;
        let field = tag >> 3;
        let wire = tag & 0x07;
        match (field, wire) {
            (1, 2) => info.symbol = r.read_string()?,
            (3, 2) => info.documentation.push(r.read_string()?),
            (5, 0) => info.kind = r.read_varint()?,
            (6, 2) => info.display_name = r.read_string()?,
            (8, 2) => info.enclosing_symbol = r.read_string()?,
            _ => r.skip_field(wire)?,
        }
    }
    Ok(info)
}

fn parse_document(bytes: &[u8]) -> Result<ScipDocument, CodeError> {
    let mut r = ProtoReader::new(bytes);
    let mut doc = ScipDocument::default();
    while !r.is_eof() {
        let tag = r.read_varint()?;
        let field = tag >> 3;
        let wire = tag & 0x07;
        match (field, wire) {
            (1, 2) => doc.relative_path = r.read_string()?,
            (2, 2) => doc.occurrences.push(parse_occurrence(r.read_bytes()?)?),
            (3, 2) => doc.symbols.push(parse_symbol_info(r.read_bytes()?)?),
            (4, 2) => doc.language = r.read_string()?,
            _ => r.skip_field(wire)?,
        }
    }
    Ok(doc)
}

fn parse_scip_index(bytes: &[u8]) -> Result<Vec<ScipDocument>, CodeError> {
    let mut r = ProtoReader::new(bytes);
    let mut docs = Vec::new();
    while !r.is_eof() {
        let tag = r.read_varint()?;
        let field = tag >> 3;
        let wire = tag & 0x07;
        match (field, wire) {
            // `Index.documents = 2`
            (2, 2) => docs.push(parse_document(r.read_bytes()?)?),
            _ => r.skip_field(wire)?,
        }
    }
    Ok(docs)
}

fn scip_symbol_short_name(scip_sym: &str) -> String {
    // SCIP descriptor suffixes: `.` (term/field), `().` (method/fn), `#` (type), `/` (module), `!` (macro).
    let tail = scip_sym
        .rsplit([' ', '/'])
        .next()
        .unwrap_or(scip_sym)
        .trim_end_matches(['.', ')', '(', '#', '!', ':']);
    let cleaned = tail
        .rsplit(['#', '.'])
        .next()
        .unwrap_or(tail)
        .trim_matches('`');
    if cleaned.is_empty() {
        scip_sym.to_owned()
    } else {
        cleaned.to_owned()
    }
}

fn scip_symbol_kind(kind_num: u64, scip_sym: &str) -> SymbolKind {
    // Subset of SCIP `SymbolInformation.Kind` enum values.
    match kind_num {
        17 => SymbolKind::Fn,
        26 | 6 | 19 => SymbolKind::Method,
        49 => SymbolKind::Struct,
        11 => SymbolKind::Enum,
        53 => SymbolKind::Trait,
        7 => SymbolKind::Class,
        21 => SymbolKind::Interface,
        54 | 55 => SymbolKind::Type,
        8 => SymbolKind::Const,
        29 | 30 | 35 => SymbolKind::Module,
        25 => SymbolKind::Macro,
        _ => {
            if scip_sym.ends_with("().") {
                if scip_sym.contains('#') {
                    SymbolKind::Method
                } else {
                    SymbolKind::Fn
                }
            } else if scip_sym.ends_with('#') {
                SymbolKind::Struct
            } else if scip_sym.ends_with('/') {
                SymbolKind::Module
            } else {
                SymbolKind::Const
            }
        }
    }
}

/// Tuple describing one synthetic SCIP occurrence: `(symbol, display_name, symbol_roles, range)`.
pub type ScipTestOccurrence<'a> = (&'a str, &'a str, u64, Vec<i64>);

/// Tuple describing one synthetic SCIP document: `(relative_path, language, occurrences)`.
pub type ScipTestDocument<'a> = (&'a str, &'a str, Vec<ScipTestOccurrence<'a>>);

/// Encode minimal SCIP bytes (helper for tests and tooling).
pub fn encode_scip_test_index(documents: &[ScipTestDocument<'_>]) -> Vec<u8> {
    fn write_varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }
    fn write_bytes(out: &mut Vec<u8>, field: u64, data: &[u8]) {
        write_varint(out, (field << 3) | 2);
        write_varint(out, data.len() as u64);
        out.extend_from_slice(data);
    }

    let mut index = Vec::new();
    for (rel_path, lang, occs) in documents {
        let mut doc = Vec::new();
        write_bytes(&mut doc, 1, rel_path.as_bytes());
        for (sym, display, roles, range) in occs {
            let mut occ = Vec::new();
            let mut packed_range = Vec::new();
            for &r in range {
                write_varint(&mut packed_range, r as u64);
            }
            write_bytes(&mut occ, 1, &packed_range);
            write_bytes(&mut occ, 2, sym.as_bytes());
            if *roles != 0 {
                write_varint(&mut occ, 3 << 3);
                write_varint(&mut occ, *roles);
            }
            write_bytes(&mut doc, 2, &occ);

            if (*roles & SCIP_ROLE_DEFINITION) != 0 {
                let mut info = Vec::new();
                write_bytes(&mut info, 1, sym.as_bytes());
                if !display.is_empty() {
                    write_bytes(&mut info, 6, display.as_bytes());
                }
                write_bytes(&mut doc, 3, &info);
            }
        }
        write_bytes(&mut doc, 4, lang.as_bytes());
        write_bytes(&mut index, 2, &doc);
    }
    index
}

/// Import a SCIP protobuf byte stream into a worktree's disposable SQLite DB, upgrading covered
/// files to `source_backend = 'scip'` and `confidence = 'compiler_exact'`.
pub fn import_scip_bytes(
    registry: &CodeRegistry,
    worktree_input: &Path,
    scip_bytes: &[u8],
) -> Result<ScipImportReport, CodeError> {
    let (root, worktree_hash) = resolve_worktree_root(worktree_input)?;
    let db_path = registry.worktree_db_path(&worktree_hash);
    let docs = parse_scip_index(scip_bytes)?;
    let mut conn = open_worktree_rw(&db_path)?;
    let now = now_ms();

    // First map every SCIP symbol string across the whole index to a deterministic `symbols.id`.
    let mut scip_sym_to_id: HashMap<String, String> = HashMap::new();
    let mut scip_sym_info: HashMap<String, &ScipSymbolInfo> = HashMap::new();
    for doc in &docs {
        for info in &doc.symbols {
            scip_sym_info.insert(info.symbol.clone(), info);
        }
    }
    for doc in &docs {
        let rel = doc
            .relative_path
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_owned();
        for occ in &doc.occurrences {
            if (occ.symbol_roles & SCIP_ROLE_DEFINITION) != 0
                && !occ.symbol.is_empty()
                && !occ.symbol.starts_with("local ")
            {
                let id = sha256_hex(format!("scip\0{}\0{}", rel, occ.symbol).as_bytes())[..32]
                    .to_owned();
                scip_sym_to_id.entry(occ.symbol.clone()).or_insert(id);
            }
        }
    }

    let mut symbols_upserted = 0usize;
    let mut exact_refs_upserted = 0usize;
    let tx = conn.transaction()?;

    for doc in &docs {
        let rel = doc
            .relative_path
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_owned();
        if rel.is_empty() {
            continue;
        }
        let abs = root.join(&rel);
        let source_text = fs::read_to_string(&abs).unwrap_or_default();
        let lang = if !doc.language.is_empty() {
            doc.language.to_ascii_lowercase()
        } else {
            Language::detect(Path::new(&rel))
                .map(|l| l.as_str().to_owned())
                .unwrap_or_else(|| "unknown".to_owned())
        };
        let content_hash = sha256_hex(source_text.as_bytes());
        tx.execute(
            "INSERT INTO files(path, mtime_ns, size_bytes, content_hash, lang, indexed_at) \
             VALUES (?1, 0, ?2, ?3, ?4, ?5) \
             ON CONFLICT(path) DO UPDATE SET \
               content_hash = excluded.content_hash, \
               lang = excluded.lang, \
               indexed_at = excluded.indexed_at",
            params![rel, source_text.len() as i64, content_hash, lang, now],
        )?;

        // Replace prior symbols/refs for this SCIP-covered file so compiler-exact edges win.
        tx.execute("DELETE FROM code_fts WHERE file_path = ?1", params![rel])?;
        tx.execute("DELETE FROM refs WHERE file_path = ?1", params![rel])?;
        tx.execute("DELETE FROM symbols WHERE file_path = ?1", params![rel])?;

        // Track definition line ranges in this file so reference occurrences attach to their
        // enclosing `source_symbol_id`.
        let mut def_spans: Vec<(usize, usize, String)> = Vec::new();
        let mut defs_by_sym: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for occ in &doc.occurrences {
            if (occ.symbol_roles & SCIP_ROLE_DEFINITION) == 0
                || occ.symbol.is_empty()
                || occ.symbol.starts_with("local ")
            {
                continue;
            }
            let start_line = occ.range.first().copied().unwrap_or(0).max(0) as usize + 1;
            let end_line = if occ.range.len() >= 4 {
                occ.range[2].max(0) as usize + 1
            } else {
                start_line
            }
            .max(start_line);
            defs_by_sym
                .entry(occ.symbol.clone())
                .or_insert((start_line, end_line));
        }

        for (scip_sym, (start_line, end_line)) in &defs_by_sym {
            let Some(sym_id) = scip_sym_to_id.get(scip_sym) else {
                continue;
            };
            let info = scip_sym_info.get(scip_sym);
            let name = info
                .map(|i| i.display_name.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| scip_symbol_short_name(scip_sym));
            let kind = scip_symbol_kind(info.map(|i| i.kind).unwrap_or(0), scip_sym);
            let doc_comment = info
                .map(|i| i.documentation.join("\n"))
                .unwrap_or_default()
                .chars()
                .take(1_000)
                .collect::<String>();
            let parent_id = info
                .map(|i| i.enclosing_symbol.as_str())
                .filter(|s| !s.is_empty())
                .and_then(|enc| scip_sym_to_id.get(enc))
                .cloned();
            let line_text = source_text
                .lines()
                .nth(start_line.saturating_sub(1))
                .unwrap_or("")
                .trim()
                .to_owned();
            let signature = if line_text.is_empty() {
                name.clone()
            } else {
                line_text.chars().take(240).collect()
            };
            let body_hash = sha256_hex(format!("{scip_sym}:{signature}").as_bytes());
            tx.execute(
                "INSERT INTO symbols \
                   (id, file_path, name, qualified_name, kind, parent_id, start_line, end_line, \
                    signature, doc_comment, body_hash, source_backend) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'scip')",
                params![
                    sym_id,
                    rel,
                    name,
                    scip_sym,
                    kind.as_str(),
                    parent_id,
                    *start_line as i64,
                    *end_line as i64,
                    signature,
                    doc_comment,
                    body_hash,
                ],
            )?;
            let tokens = split_identifier_tokens(&format!("{name} {scip_sym}"));
            tx.execute(
                "INSERT INTO code_fts(symbol_id, file_path, name_tokens, signature, doc_comment, body_snippet) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![sym_id, rel, tokens, signature, doc_comment, line_text],
            )?;
            def_spans.push((*start_line, *end_line, sym_id.clone()));
            symbols_upserted += 1;
        }
        def_spans.sort_by_key(|(s, e, _)| (*s, *e));

        // Insert reference occurrences with `confidence = 'compiler_exact'`.
        for occ in &doc.occurrences {
            if (occ.symbol_roles & SCIP_ROLE_DEFINITION) != 0
                || occ.symbol.is_empty()
                || occ.symbol.starts_with("local ")
            {
                continue;
            }
            let line = occ.range.first().copied().unwrap_or(0).max(0) as usize + 1;
            let col = occ.range.get(1).copied().unwrap_or(0).max(0) as usize;
            let target_id = scip_sym_to_id.get(&occ.symbol).cloned();
            let target_name = scip_symbol_short_name(&occ.symbol);
            let ref_kind = if (occ.symbol_roles & SCIP_ROLE_IMPORT) != 0 {
                "import"
            } else {
                "call"
            };
            // Enclosing symbol: nearest definition starting at or before `line`.
            let source_sym_id = def_spans
                .iter()
                .rev()
                .find(|(s, _, id)| *s <= line && target_id.as_deref() != Some(id.as_str()))
                .map(|(_, _, id)| id.clone());
            tx.execute(
                "INSERT INTO refs \
                   (file_path, source_symbol_id, target_name, target_symbol_id, line, col, kind, \
                    confidence, source_backend) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'compiler_exact', 'scip')",
                params![
                    rel,
                    source_sym_id,
                    target_name,
                    target_id,
                    line as i64,
                    col as i64,
                    ref_kind,
                ],
            )?;
            exact_refs_upserted += 1;
        }
    }

    let total_files: usize = tx
        .query_row("SELECT count(*) FROM files", [], |r| r.get::<_, i64>(0))?
        .max(0) as usize;
    let total_symbols: usize = tx
        .query_row("SELECT count(*) FROM symbols", [], |r| r.get::<_, i64>(0))?
        .max(0) as usize;
    tx.commit()?;
    drop(conn);

    let git_head = read_git_head(&root);
    let size_bytes = sqlite_bundle_size_bytes(&db_path);
    let project_slug = root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo")
        .to_ascii_lowercase();
    registry.upsert_worktree(&WorktreeEntry {
        worktree_hash,
        canonical_root: root.to_string_lossy().into_owned(),
        project_slug,
        git_head,
        db_path: db_path.to_string_lossy().into_owned(),
        file_count: total_files,
        symbol_count: total_symbols,
        size_bytes,
        last_synced_at: now,
        last_accessed_at: now,
    })?;

    Ok(ScipImportReport {
        worktree_root: root.to_string_lossy().into_owned(),
        documents_imported: docs.len(),
        symbols_upserted,
        exact_refs_upserted,
    })
}

/// Import a SCIP file from disk (`index.scip`) into a worktree's disposable DB.
pub fn import_scip_file(
    registry: &CodeRegistry,
    worktree_input: &Path,
    scip_file: &Path,
) -> Result<ScipImportReport, CodeError> {
    let bytes = fs::read(scip_file)?;
    import_scip_bytes(registry, worktree_input, &bytes)
}
