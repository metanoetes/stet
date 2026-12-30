//! Phase 3 Semantic Code Embeddings (`code_embed` + `code_vec` via `sqlite-vec`).
//!
//! Strictly disjoint from `vault.db`'s prose `nodes_semantic_vec`:
//! - Never reads `vault.key` or `vault_only` notes.
//! - Stores only env-var names (`api_key_env`), never raw Bearer tokens.
//! - Uses stdlib TCP/Unix HTTP for loopback/local Ollama endpoints and zero-argv
//!   `curl --config -` over stdin for `https://` endpoints (Voyage / OpenAI / OpenRouter).

use std::env;
use std::path::Path;
use std::time::Duration;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stet_ipc::http::{post_json_endpoint, validate_api_key_env_name, HttpPostOptions};

use crate::schema::{ensure_code_vec_table, open_worktree_rw};
use crate::{now_ms, CodeError};

const EMBED_BATCH_SIZE: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeEmbedConfig {
    /// Model ID, e.g. `voyage-code-3`, `nomic-embed-text`, or `text-embedding-3-small`.
    pub model: String,
    /// OpenAI-compatible, Voyage (`/v1/embeddings`), or Ollama (`/api/embed`) endpoint URL.
    pub endpoint: String,
    /// Optional POSIX env-var name carrying the Bearer token (never the raw secret).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeEmbedReport {
    pub model: String,
    pub dimension: usize,
    pub embedded_symbols: usize,
    pub skipped_unchanged: usize,
    pub total_symbols: usize,
}

pub fn vector_to_blob(vec: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

pub fn l2_normalize(mut vec: Vec<f32>) -> Vec<f32> {
    let norm: f64 = vec
        .iter()
        .map(|&v| (v as f64) * (v as f64))
        .sum::<f64>()
        .sqrt();
    if norm > 1e-12 && norm.is_finite() {
        let inv = (1.0 / norm) as f32;
        for v in &mut vec {
            *v *= inv;
        }
    }
    vec
}

fn validate_endpoint(endpoint: &str) -> Result<(), CodeError> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() || trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
        return Err(CodeError::InvalidInput(
            "code_embed endpoint must be 1..=512 printable chars".into(),
        ));
    }
    if !trimmed.starts_with("http://")
        && !trimmed.starts_with("https://")
        && !trimmed.starts_with("unix://")
    {
        return Err(CodeError::InvalidInput(
            "code_embed endpoint must start with http://, https://, or unix://".into(),
        ));
    }
    Ok(())
}

fn resolve_api_key(api_key_env: Option<&str>) -> Result<Option<String>, CodeError> {
    let Some(raw_name) = api_key_env.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    validate_api_key_env_name(raw_name, "code_embed.api_key_env")
        .map_err(CodeError::InvalidInput)?;
    let val = env::var(raw_name).ok().filter(|s| !s.trim().is_empty());
    Ok(val)
}

fn post_json_raw(
    endpoint: &str,
    body_bytes: &[u8],
    bearer: Option<&str>,
    timeout: Duration,
) -> Result<Value, CodeError> {
    validate_endpoint(endpoint)?;
    let (status_code, body_text) = post_json_endpoint(
        endpoint,
        bearer,
        body_bytes,
        HttpPostOptions {
            timeout,
            ..HttpPostOptions::default()
        },
    )
    .map_err(CodeError::Embed)?;
    if !(200..300).contains(&status_code) {
        return Err(CodeError::Embed(format!(
            "embed endpoint returned HTTP {status_code}: {}",
            body_text.trim()
        )));
    }
    serde_json::from_str(&body_text)
        .map_err(|e| CodeError::Embed(format!("invalid embed response JSON: {e}")))
}

/// Request normalized embeddings for `texts` from an OpenAI/Voyage/Ollama-compatible endpoint.
pub fn fetch_embeddings(
    cfg: &CodeEmbedConfig,
    texts: &[String],
    input_type: &str,
    timeout: Duration,
) -> Result<Vec<Vec<f32>>, CodeError> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let bearer = resolve_api_key(cfg.api_key_env.as_deref())?;
    let clean_model = cfg
        .model
        .trim()
        .strip_prefix("voyage:")
        .or_else(|| cfg.model.trim().strip_prefix("ollama/"))
        .or_else(|| cfg.model.trim().strip_prefix("local/"))
        .unwrap_or(cfg.model.trim());
    let is_voyage = cfg.endpoint.contains("voyageai.com") || cfg.model.starts_with("voyage:");
    let payload = if is_voyage {
        json!({
            "model": clean_model,
            "input": texts,
            "input_type": input_type,
        })
    } else {
        json!({
            "model": clean_model,
            "input": texts,
        })
    };
    let bytes = serde_json::to_vec(&payload)?;
    let resp = post_json_raw(&cfg.endpoint, &bytes, bearer.as_deref(), timeout)?;

    // Support both Ollama `{ "embeddings": [[...], ...] }` and OpenAI/Voyage
    // `{ "data": [{ "embedding": [...] }, ...] }`.
    let mut vectors = Vec::with_capacity(texts.len());
    if let Some(arr) = resp.get("embeddings").and_then(Value::as_array) {
        for item in arr {
            let v: Vec<f32> = item
                .as_array()
                .ok_or_else(|| CodeError::Embed("embedding entry is not an array".into()))?
                .iter()
                .map(|x| x.as_f64().unwrap_or(0.0) as f32)
                .collect();
            vectors.push(l2_normalize(v));
        }
    } else if let Some(arr) = resp.get("data").and_then(Value::as_array) {
        for item in arr {
            let emb = item
                .get("embedding")
                .and_then(Value::as_array)
                .ok_or_else(|| CodeError::Embed("data[].embedding missing".into()))?;
            let v: Vec<f32> = emb
                .iter()
                .map(|x| x.as_f64().unwrap_or(0.0) as f32)
                .collect();
            vectors.push(l2_normalize(v));
        }
    } else {
        return Err(CodeError::Embed(
            "embed response missing `data` or `embeddings` array".into(),
        ));
    }
    if vectors.len() != texts.len() {
        return Err(CodeError::Embed(format!(
            "embed response returned {} vectors for {} inputs",
            vectors.len(),
            texts.len()
        )));
    }
    Ok(vectors)
}

/// Embed a single search query with a short timeout (1.5s default), returning `None` on failure so
/// `code_search` degrades gracefully to lexical FTS5.
pub fn embed_query(cfg: &CodeEmbedConfig, query: &str) -> Option<Vec<f32>> {
    let inputs = vec![query.trim().to_owned()];
    fetch_embeddings(cfg, &inputs, "query", Duration::from_millis(2_500))
        .ok()
        .and_then(|mut v| v.pop())
}

/// Backfill `code_vec` for all symbols in `db_path` whose `(model, body_hash)` is missing or stale.
pub fn backfill_code_embeddings(
    db_path: &Path,
    cfg: &CodeEmbedConfig,
    limit: Option<usize>,
) -> Result<CodeEmbedReport, CodeError> {
    let conn = open_worktree_rw(db_path)?;

    // Check active code embedding model; if switching models, wipe `code_vec` + `code_embed_meta`.
    let prev_model: Option<String> = conn
        .query_row(
            "SELECT value FROM code_meta WHERE key = 'embedding_model'",
            [],
            |r| r.get(0),
        )
        .ok();
    if prev_model.as_deref().is_some_and(|m| m != cfg.model.trim()) {
        conn.execute_batch("DROP TABLE IF EXISTS code_vec; DELETE FROM code_embed_meta;")?;
    }

    let total_symbols: usize = conn
        .query_row("SELECT count(*) FROM symbols", [], |r| r.get::<_, i64>(0))?
        .max(0) as usize;

    let mut pending: Vec<(String, String, String)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT s.id, s.body_hash, \
                    s.file_path || '\n' || s.qualified_name || '\n' || s.signature || '\n' || s.doc_comment \
             FROM symbols s \
             LEFT JOIN code_embed_meta m ON m.symbol_id = s.id \
             WHERE m.symbol_id IS NULL OR m.model <> ?1 OR m.body_hash <> s.body_hash \
             ORDER BY s.file_path, s.start_line",
        )?;
        let rows = stmt.query_map(params![cfg.model.trim()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            pending.push(row?);
            if let Some(max) = limit {
                if pending.len() >= max {
                    break;
                }
            }
        }
    }

    let skipped_unchanged = total_symbols.saturating_sub(pending.len());
    if pending.is_empty() {
        let dim: usize = conn
            .query_row(
                "SELECT value FROM code_meta WHERE key = 'embedding_dim'",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        return Ok(CodeEmbedReport {
            model: cfg.model.trim().to_owned(),
            dimension: dim,
            embedded_symbols: 0,
            skipped_unchanged,
            total_symbols,
        });
    }

    let mut dim = 0usize;
    let mut embedded = 0usize;
    let now = now_ms();

    for chunk in pending.chunks(EMBED_BATCH_SIZE) {
        let texts: Vec<String> = chunk.iter().map(|(_, _, t)| t.clone()).collect();
        let vecs = fetch_embeddings(cfg, &texts, "document", Duration::from_secs(30))?;
        let batch_dim = vecs.first().map(Vec::len).unwrap_or(0);
        if batch_dim == 0 {
            return Err(CodeError::Embed("received 0-dimensional embedding".into()));
        }
        if dim == 0 {
            dim = batch_dim;
            ensure_code_vec_table(&conn, dim)?;
            conn.execute(
                "INSERT INTO code_meta(key, value) VALUES ('embedding_model', ?1) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![cfg.model.trim()],
            )?;
        }
        let tx = conn.unchecked_transaction()?;
        {
            let mut del_vec = tx.prepare("DELETE FROM code_vec WHERE symbol_id = ?1")?;
            let mut ins_vec =
                tx.prepare("INSERT INTO code_vec(symbol_id, embedding) VALUES (?1, ?2)")?;
            let mut ins_meta = tx.prepare(
                "INSERT INTO code_embed_meta(symbol_id, model, body_hash, updated_at) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(symbol_id) DO UPDATE SET \
                   model = excluded.model, \
                   body_hash = excluded.body_hash, \
                   updated_at = excluded.updated_at",
            )?;
            for ((sym_id, body_hash, _), vec) in chunk.iter().zip(vecs.iter()) {
                if vec.len() != dim {
                    return Err(CodeError::Embed(format!(
                        "dimension mismatch: expected {dim}, got {}",
                        vec.len()
                    )));
                }
                let blob = vector_to_blob(vec);
                del_vec.execute(params![sym_id])?;
                ins_vec.execute(params![sym_id, blob])?;
                ins_meta.execute(params![sym_id, cfg.model.trim(), body_hash, now])?;
                embedded += 1;
            }
        }
        tx.commit()?;
    }

    Ok(CodeEmbedReport {
        model: cfg.model.trim().to_owned(),
        dimension: dim,
        embedded_symbols: embedded,
        skipped_unchanged,
        total_symbols,
    })
}
