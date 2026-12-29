//! Concurrent read-only WAL query engine for Plane 3 (`stet-code`):
//! - `code_search`: identifier-aware FTS5 BM25 + optional Phase 3 `code_vec` RRF fusion
//! - `code_def`: symbol definitions (exact + qualified)
//! - `code_refs`: all references (`call`, `import`, `type_ref`, `impl`, `export`)
//! - `code_callers` / `code_callees`: directed call-graph traversal with confidence tags
//! - `code_blast`: bounded reverse-BFS transitive impact set (source + test files)

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use rusqlite::{params, params_from_iter, Connection};
use serde::{Deserialize, Serialize};

use crate::extract::split_identifier_tokens;
use crate::schema::{code_vec_exists, open_worktree_ro};
use crate::CodeError;

const RRF_K: f64 = 60.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SymbolView {
    pub id: String,
    pub file_path: String,
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub doc_comment: String,
    pub source_backend: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RefView {
    pub file_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_symbol_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_qualified_name: Option<String>,
    pub target_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_symbol_id: Option<String>,
    pub line: usize,
    pub col: usize,
    pub kind: String,
    pub confidence: String,
    pub source_backend: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CodeSearchRequest {
    pub query: String,
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub path_prefix: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    /// Optional precomputed semantic query vector (from `code_embed` in Phase 3).
    #[serde(default, skip_serializing)]
    pub query_embedding: Option<Vec<f32>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CodeSearchHit {
    pub symbol: SymbolView,
    pub score: f64,
    pub routes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CodeSearchResult {
    pub query: String,
    pub abstained: bool,
    pub semantic_active: bool,
    pub items: Vec<CodeSearchHit>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CallEdgeView {
    pub symbol: SymbolView,
    pub file_path: String,
    pub line: usize,
    pub depth: usize,
    pub confidence: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlastReport {
    pub symbol: String,
    pub roots: Vec<SymbolView>,
    pub max_depth: usize,
    pub impacted_callers: Vec<CallEdgeView>,
    pub impacted_files: Vec<String>,
    pub impacted_test_files: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolViewMode {
    Def,
    Refs,
    Callers,
    Callees,
    Blast,
    Summary,
}

impl SymbolViewMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "def" | "defs" | "definition" => Some(Self::Def),
            "refs" | "references" => Some(Self::Refs),
            "callers" => Some(Self::Callers),
            "callees" => Some(Self::Callees),
            "blast" | "impact" => Some(Self::Blast),
            "summary" => Some(Self::Summary),
            _ => None,
        }
    }
}

fn row_to_symbol(r: &rusqlite::Row<'_>) -> rusqlite::Result<SymbolView> {
    Ok(SymbolView {
        id: r.get(0)?,
        file_path: r.get(1)?,
        name: r.get(2)?,
        qualified_name: r.get(3)?,
        kind: r.get(4)?,
        parent_id: r.get(5)?,
        start_line: r.get::<_, i64>(6)?.max(1) as usize,
        end_line: r.get::<_, i64>(7)?.max(1) as usize,
        signature: r.get(8)?,
        doc_comment: r.get(9)?,
        source_backend: r.get(10)?,
    })
}

const SYM_COLS: &str = "\
    s.id, s.file_path, s.name, s.qualified_name, s.kind, s.parent_id, \
    s.start_line, s.end_line, s.signature, s.doc_comment, s.source_backend";

fn build_fts_query(raw: &str) -> Option<String> {
    let expanded = split_identifier_tokens(raw);
    let mut terms: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for tok in expanded.split_whitespace() {
        let clean: String = tok
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if clean.is_empty() {
            continue;
        }
        let lower = clean.to_ascii_lowercase();
        if seen.insert(lower.clone()) {
            terms.push(format!("\"{lower}\""));
        }
        if terms.len() >= 16 {
            break;
        }
    }
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" OR "))
    }
}

fn load_symbols_by_ids(
    conn: &Connection,
    ids: &[String],
) -> Result<BTreeMap<String, SymbolView>, CodeError> {
    let mut out = BTreeMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let mut stmt = conn.prepare(&format!("SELECT {SYM_COLS} FROM symbols s WHERE s.id = ?1"))?;
    for id in ids {
        if let Ok(sym) = stmt.query_row(params![id], row_to_symbol) {
            out.insert(sym.id.clone(), sym);
        }
    }
    Ok(out)
}

fn matches_filters(
    conn: &Connection,
    sym: &SymbolView,
    lang_filter: Option<&str>,
    kind_filter: Option<&str>,
    path_prefix: Option<&str>,
) -> bool {
    if let Some(k) = kind_filter {
        if !sym.kind.eq_ignore_ascii_case(k) {
            return false;
        }
    }
    if let Some(pref) = path_prefix {
        let clean_pref = pref.replace('\\', "/").trim_start_matches("./").to_owned();
        if !sym.file_path.starts_with(&clean_pref) && !sym.file_path.contains(&clean_pref) {
            return false;
        }
    }
    if let Some(want_lang) = lang_filter {
        let file_lang: Option<String> = conn
            .query_row(
                "SELECT lang FROM files WHERE path = ?1",
                params![sym.file_path],
                |r| r.get(0),
            )
            .ok();
        if !file_lang
            .as_deref()
            .is_some_and(|l| l.eq_ignore_ascii_case(want_lang))
        {
            return false;
        }
    }
    true
}

/// Hybrid lexical FTS5 + optional semantic `code_vec` search inside one worktree DB.
pub fn code_search(db_path: &Path, req: &CodeSearchRequest) -> Result<CodeSearchResult, CodeError> {
    let query = req.query.trim();
    if query.is_empty() {
        return Err(CodeError::InvalidInput("query must not be empty".into()));
    }
    let limit = req.limit.unwrap_or(15).clamp(1, 100);
    let conn = open_worktree_ro(db_path)?;

    let mut exact_ranks: Vec<String> = Vec::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT {SYM_COLS} FROM symbols s \
             WHERE lower(s.name) = lower(?1) OR lower(s.qualified_name) = lower(?1) \
             ORDER BY CASE WHEN lower(s.qualified_name) = lower(?1) THEN 0 ELSE 1 END, \
                      s.file_path, s.start_line \
             LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![query, (limit * 2) as i64], row_to_symbol)?;
        for row in rows {
            let sym = row?;
            if matches_filters(
                &conn,
                &sym,
                req.lang.as_deref(),
                req.kind.as_deref(),
                req.path_prefix.as_deref(),
            ) {
                exact_ranks.push(sym.id);
            }
        }
    }

    let mut bm25_ranks: Vec<String> = Vec::new();
    if let Some(expr) = build_fts_query(query) {
        let pool = (limit * 8).max(64) as i64;
        let mut stmt = conn.prepare(
            "SELECT symbol_id FROM code_fts \
             WHERE code_fts MATCH ?1 \
             ORDER BY bm25(code_fts, 0.5, 4.0, 2.0, 1.2, 0.8) \
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![expr, pool], |r| r.get::<_, String>(0))?;
        let raw_ids: Vec<String> = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let hydrated = load_symbols_by_ids(&conn, &raw_ids)?;
        for id in raw_ids {
            if let Some(sym) = hydrated.get(&id) {
                if matches_filters(
                    &conn,
                    sym,
                    req.lang.as_deref(),
                    req.kind.as_deref(),
                    req.path_prefix.as_deref(),
                ) {
                    bm25_ranks.push(id);
                }
            }
        }
    }

    // Optional Phase 3 semantic vector route (`code_vec`).
    let mut vec_ranks: Vec<String> = Vec::new();
    let mut semantic_active = false;
    if let Some(ref qvec) = req.query_embedding {
        if !qvec.is_empty() && code_vec_exists(&conn) {
            let blob = crate::embed::vector_to_blob(qvec);
            let k = (limit * 6).max(48) as i64;
            if let Ok(mut stmt) = conn.prepare(
                "SELECT symbol_id, distance FROM code_vec \
                 WHERE embedding MATCH ?1 AND k = ?2 \
                 ORDER BY distance ASC",
            ) {
                if let Ok(rows) = stmt.query_map(params![blob, k], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
                }) {
                    semantic_active = true;
                    let raw: Vec<(String, f64)> = rows.filter_map(Result::ok).collect();
                    let ids: Vec<String> = raw.iter().map(|(id, _)| id.clone()).collect();
                    let hydrated = load_symbols_by_ids(&conn, &ids)?;
                    for (id, dist) in raw {
                        // L2 distance on unit vectors: cos = 1 - d^2 / 2; abstain below 0.25 cosine.
                        let cos = 1.0 - (dist * dist) / 2.0;
                        if cos < 0.25 {
                            continue;
                        }
                        if let Some(sym) = hydrated.get(&id) {
                            if matches_filters(
                                &conn,
                                sym,
                                req.lang.as_deref(),
                                req.kind.as_deref(),
                                req.path_prefix.as_deref(),
                            ) {
                                vec_ranks.push(id);
                            }
                        }
                    }
                }
            }
        }
    }

    // Reciprocal Rank Fusion (`exact` 2.0 + `bm25` 1.0 + `vector` 1.0).
    let mut scores: BTreeMap<String, (f64, Vec<String>)> = BTreeMap::new();
    for (rank, id) in exact_ranks.iter().enumerate() {
        let e = scores
            .entry(id.clone())
            .or_insert_with(|| (0.0, Vec::new()));
        e.0 += 2.0 / (RRF_K + (rank as f64) + 1.0);
        e.1.push("exact".to_owned());
    }
    for (rank, id) in bm25_ranks.iter().enumerate() {
        let e = scores
            .entry(id.clone())
            .or_insert_with(|| (0.0, Vec::new()));
        e.0 += 1.0 / (RRF_K + (rank as f64) + 1.0);
        e.1.push("bm25".to_owned());
    }
    for (rank, id) in vec_ranks.iter().enumerate() {
        let e = scores
            .entry(id.clone())
            .or_insert_with(|| (0.0, Vec::new()));
        e.0 += 1.0 / (RRF_K + (rank as f64) + 1.0);
        e.1.push("vector".to_owned());
    }

    let mut ranked: Vec<(String, f64, Vec<String>)> =
        scores.into_iter().map(|(id, (s, r))| (id, s, r)).collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(limit);

    let top_ids: Vec<String> = ranked.iter().map(|(id, _, _)| id.clone()).collect();
    let hydrated = load_symbols_by_ids(&conn, &top_ids)?;
    let max_possible = 2.0 / (RRF_K + 1.0) + 1.0 / (RRF_K + 1.0);
    let items: Vec<CodeSearchHit> = ranked
        .into_iter()
        .filter_map(|(id, score, routes)| {
            hydrated.get(&id).map(|sym| CodeSearchHit {
                symbol: sym.clone(),
                score: (score / max_possible).min(1.0),
                routes,
            })
        })
        .collect();

    Ok(CodeSearchResult {
        query: query.to_owned(),
        abstained: items.is_empty(),
        semantic_active,
        items,
    })
}

/// Find definitions matching bare or qualified `symbol` (prioritizing `compiler_exact` SCIP defs
/// and optional `path_hint`).
pub fn code_def(
    db_path: &Path,
    symbol: &str,
    path_hint: Option<&str>,
    limit: usize,
) -> Result<Vec<SymbolView>, CodeError> {
    let clean = symbol.trim();
    if clean.is_empty() {
        return Err(CodeError::InvalidInput("symbol must not be empty".into()));
    }
    let bare = clean.rsplit([':', '.', '/']).next().unwrap_or(clean);
    let conn = open_worktree_ro(db_path)?;
    let cap = limit.clamp(1, 100) as i64;
    let mut stmt = conn.prepare(&format!(
        "SELECT {SYM_COLS} FROM symbols s \
         WHERE s.qualified_name = ?1 OR s.name = ?1 OR s.name = ?2 \
         ORDER BY \
           CASE WHEN s.qualified_name = ?1 THEN 0 \
                WHEN s.name = ?1 THEN 1 \
                ELSE 2 END, \
           CASE WHEN s.source_backend = 'scip' THEN 0 ELSE 1 END, \
           s.file_path, s.start_line \
         LIMIT ?3"
    ))?;
    let rows = stmt.query_map(params![clean, bare, cap * 2], row_to_symbol)?;
    let mut out: Vec<SymbolView> = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    if let Some(hint) = path_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let clean_hint = hint.replace('\\', "/");
        out.sort_by_key(|s| {
            if s.file_path == clean_hint || s.file_path.ends_with(&format!("/{clean_hint}")) {
                0usize
            } else if s.file_path.contains(&clean_hint) {
                1usize
            } else {
                2usize
            }
        });
    }
    out.truncate(limit.clamp(1, 100));
    Ok(out)
}

/// Find all references (`call`, `import`, `type_ref`, `impl`, `export`) targeting `symbol`.
pub fn code_refs(
    db_path: &Path,
    symbol: &str,
    kind: Option<&str>,
    limit: usize,
) -> Result<Vec<RefView>, CodeError> {
    let clean = symbol.trim();
    if clean.is_empty() {
        return Err(CodeError::InvalidInput("symbol must not be empty".into()));
    }
    let defs = code_def(db_path, clean, None, 16)?;
    let def_ids: Vec<String> = defs.iter().map(|d| d.id.clone()).collect();
    let bare = clean.rsplit([':', '.', '/']).next().unwrap_or(clean);
    let conn = open_worktree_ro(db_path)?;

    let mut sql = String::from(
        "SELECT r.file_path, r.source_symbol_id, src.qualified_name, r.target_name, \
                r.target_symbol_id, r.line, r.col, r.kind, r.confidence, r.source_backend \
         FROM refs r \
         LEFT JOIN symbols src ON src.id = r.source_symbol_id \
         WHERE (",
    );
    let mut sql_params: Vec<rusqlite::types::Value> = Vec::new();
    sql_params.push(rusqlite::types::Value::Text(bare.to_owned()));
    sql.push_str("(r.target_symbol_id IS NULL AND r.target_name = ?1)");
    if !def_ids.is_empty() {
        let mut placeholders = Vec::with_capacity(def_ids.len());
        for did in &def_ids {
            sql_params.push(rusqlite::types::Value::Text(did.clone()));
            placeholders.push(format!("?{}", sql_params.len()));
        }
        sql.push_str(&format!(
            " OR r.target_symbol_id IN ({})",
            placeholders.join(", ")
        ));
    }
    sql.push(')');
    if let Some(k) = kind.map(str::trim).filter(|s| !s.is_empty()) {
        sql_params.push(rusqlite::types::Value::Text(k.to_ascii_lowercase()));
        sql.push_str(&format!(" AND r.kind = ?{}", sql_params.len()));
    }
    sql_params.push(rusqlite::types::Value::Integer(limit.clamp(1, 200) as i64));
    sql.push_str(&format!(
        " ORDER BY CASE r.confidence WHEN 'compiler_exact' THEN 0 WHEN 'scoped' THEN 1 ELSE 2 END, \
                   r.file_path, r.line, r.col \
          LIMIT ?{}",
        sql_params.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(sql_params.iter()), |r| {
        Ok(RefView {
            file_path: r.get(0)?,
            source_symbol_id: r.get(1)?,
            source_qualified_name: r.get(2)?,
            target_name: r.get(3)?,
            target_symbol_id: r.get(4)?,
            line: r.get::<_, i64>(5)?.max(1) as usize,
            col: r.get::<_, i64>(6)?.max(0) as usize,
            kind: r.get(7)?,
            confidence: r.get(8)?,
            source_backend: r.get(9)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Directed callers of `symbol` up to `max_depth` (1..=5).
pub fn code_callers(
    db_path: &Path,
    symbol: &str,
    path_hint: Option<&str>,
    max_depth: usize,
    limit: usize,
) -> Result<Vec<CallEdgeView>, CodeError> {
    let defs = code_def(db_path, symbol, path_hint, 8)?;
    let conn = open_worktree_ro(db_path)?;
    let max_d = max_depth.clamp(1, 5);
    let cap = limit.clamp(1, 200);

    let mut visited: BTreeSet<String> = defs.iter().map(|d| d.id.clone()).collect();
    let mut queue: VecDeque<(Option<String>, String, usize)> = VecDeque::new();
    if defs.is_empty() {
        let bare = symbol
            .trim()
            .rsplit([':', '.', '/'])
            .next()
            .unwrap_or(symbol.trim());
        queue.push_back((None, bare.to_owned(), 0));
    } else {
        for d in &defs {
            queue.push_back((Some(d.id.clone()), d.name.clone(), 0));
        }
    }

    let mut out = Vec::new();
    let mut stmt_by_id = conn.prepare(&format!(
        "SELECT {SYM_COLS}, r.file_path, r.line, r.confidence \
         FROM refs r \
         JOIN symbols s ON s.id = r.source_symbol_id \
         WHERE r.kind = 'call' AND r.target_symbol_id = ?1 \
         ORDER BY CASE r.confidence WHEN 'compiler_exact' THEN 0 WHEN 'scoped' THEN 1 ELSE 2 END, \
                  r.file_path, r.line"
    ))?;
    let mut stmt_by_name = conn.prepare(&format!(
        "SELECT {SYM_COLS}, r.file_path, r.line, r.confidence \
         FROM refs r \
         JOIN symbols s ON s.id = r.source_symbol_id \
         WHERE r.kind = 'call' AND r.target_symbol_id IS NULL AND r.target_name = ?1 \
         ORDER BY r.file_path, r.line"
    ))?;

    while let Some((sym_id, sym_name, depth)) = queue.pop_front() {
        if depth >= max_d || out.len() >= cap {
            break;
        }
        let mut hits: Vec<(SymbolView, String, usize, String)> = Vec::new();
        if let Some(ref sid) = sym_id {
            let rows = stmt_by_id.query_map(params![sid], |r| {
                Ok((
                    row_to_symbol(r)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, i64>(12)?.max(1) as usize,
                    r.get::<_, String>(13)?,
                ))
            })?;
            for row in rows {
                hits.push(row?);
            }
        }
        // Also surface unresolved bare-name calls (transparently labeled `name_match`).
        let rows = stmt_by_name.query_map(params![sym_name], |r| {
            Ok((
                row_to_symbol(r)?,
                r.get::<_, String>(11)?,
                r.get::<_, i64>(12)?.max(1) as usize,
                r.get::<_, String>(13)?,
            ))
        })?;
        for row in rows {
            hits.push(row?);
        }

        for (caller, fp, line, conf) in hits {
            if visited.insert(caller.id.clone()) {
                let next_id = caller.id.clone();
                let next_name = caller.name.clone();
                out.push(CallEdgeView {
                    symbol: caller,
                    file_path: fp,
                    line,
                    depth: depth + 1,
                    confidence: conf,
                });
                if out.len() >= cap {
                    break;
                }
                queue.push_back((Some(next_id), next_name, depth + 1));
            }
        }
    }

    Ok(out)
}

/// Directed callees invoked by `symbol` up to `max_depth` (1..=5).
pub fn code_callees(
    db_path: &Path,
    symbol: &str,
    path_hint: Option<&str>,
    max_depth: usize,
    limit: usize,
) -> Result<Vec<CallEdgeView>, CodeError> {
    let defs = code_def(db_path, symbol, path_hint, 8)?;
    if defs.is_empty() {
        return Ok(Vec::new());
    }
    let conn = open_worktree_ro(db_path)?;
    let max_d = max_depth.clamp(1, 5);
    let cap = limit.clamp(1, 200);

    let mut visited: BTreeSet<String> = defs.iter().map(|d| d.id.clone()).collect();
    let mut queue: VecDeque<(String, usize)> = defs.into_iter().map(|d| (d.id, 0)).collect();
    let mut out = Vec::new();

    let mut stmt = conn.prepare(&format!(
        "SELECT {SYM_COLS}, r.file_path, r.line, r.confidence \
         FROM refs r \
         JOIN symbols s ON s.id = r.target_symbol_id \
         WHERE r.kind = 'call' AND r.source_symbol_id = ?1 \
         ORDER BY CASE r.confidence WHEN 'compiler_exact' THEN 0 WHEN 'scoped' THEN 1 ELSE 2 END, \
                  r.line"
    ))?;

    while let Some((src_id, depth)) = queue.pop_front() {
        if depth >= max_d || out.len() >= cap {
            break;
        }
        let rows = stmt.query_map(params![src_id], |r| {
            Ok((
                row_to_symbol(r)?,
                r.get::<_, String>(11)?,
                r.get::<_, i64>(12)?.max(1) as usize,
                r.get::<_, String>(13)?,
            ))
        })?;
        for row in rows {
            let (callee, fp, line, conf) = row?;
            if visited.insert(callee.id.clone()) {
                let next_id = callee.id.clone();
                out.push(CallEdgeView {
                    symbol: callee,
                    file_path: fp,
                    line,
                    depth: depth + 1,
                    confidence: conf,
                });
                if out.len() >= cap {
                    break;
                }
                queue.push_back((next_id, depth + 1));
            }
        }
    }

    Ok(out)
}

fn is_test_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("/tests/")
        || lower.starts_with("tests/")
        || lower.contains("/test/")
        || lower.contains("_test.")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.ends_with("_tests.rs")
        || lower.ends_with("_test.go")
        || lower.ends_with("_test.py")
        || lower.starts_with("test_")
        || lower.contains("/test_")
}

/// Transitive reverse-BFS blast radius for changing `symbol`.
pub fn code_blast(
    db_path: &Path,
    symbol: &str,
    path_hint: Option<&str>,
    max_depth: usize,
    limit: usize,
) -> Result<BlastReport, CodeError> {
    let roots = code_def(db_path, symbol, path_hint, 8)?;
    let depth = max_depth.clamp(1, 5);
    let callers = code_callers(db_path, symbol, path_hint, depth, limit)?;

    let mut file_set = BTreeSet::new();
    for r in &roots {
        file_set.insert(r.file_path.clone());
    }
    for c in &callers {
        file_set.insert(c.file_path.clone());
        file_set.insert(c.symbol.file_path.clone());
    }
    let impacted_files: Vec<String> = file_set.iter().cloned().collect();
    let impacted_test_files: Vec<String> =
        file_set.into_iter().filter(|p| is_test_file(p)).collect();

    Ok(BlastReport {
        symbol: symbol.trim().to_owned(),
        roots,
        max_depth: depth,
        impacted_callers: callers,
        impacted_files,
        impacted_test_files,
    })
}
