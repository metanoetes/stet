//! Deterministic, local 384-dimensional vectors for the Stage 1 vector route.
//!
//! This is a dependency-free hashing embedder, not a semantic transformer. It gives the field a
//! real local-vector entry route (normalized 384-d vectors written to sqlite-vec) without a model
//! download or a network call. A host-level semantic embedder can replace it later by writing
//! vectors through the same `Vault::upsert_embedding` boundary; the schema and fusion are
//! unchanged.
//!
//! Every feature is hashed into [`FEATURE_BUCKETS`] independent signed slots, so two unrelated
//! features only "collide" when *all* buckets agree. With a single slot, 384 dimensions put a
//! spurious shared feature between roughly one in every 700 feature pairs, which at the cosine
//! floor in `retrieval` is indistinguishable from a real one-token match; three buckets make
//! that negligible while leaving the cosine of a genuinely shared feature unchanged.

/// Required embedding dimension (`nodes_vec.embedding float[384]`).
pub const EMBEDDING_DIM: usize = 384;

/// Independent signed slots each unigram/bigram is hashed into (multi-bucket feature hashing).
pub const FEATURE_BUCKETS: usize = 3;

fn fnv1a64(bytes: &[u8]) -> u64 {
    fnv1a64_continue(0xcbf29ce484222325, bytes)
}

/// Continue an FNV-1a 64-bit hash from `state` over `bytes`.
fn fnv1a64_continue(mut state: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        state ^= u64::from(*byte);
        state = state.wrapping_mul(0x100000001b3);
    }
    state
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '-'
}

/// Tokenize for the local hash embedder: lowercase alphanumeric runs.
fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for ch in text.chars().flat_map(char::to_lowercase) {
        if is_word_char(ch) {
            current.push(ch);
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Add `weight / FEATURE_BUCKETS` with a derived sign at each of the feature's buckets. Splitting
/// the weight this way keeps the cosine between two vectors that share the feature at exactly
/// `weight² / (|a|·|b|)`, the value a single slot would have given.
fn add_feature(vector: &mut [f32; EMBEDDING_DIM], feature: &str, weight: f32) {
    let base = fnv1a64(feature.as_bytes());
    let share = weight / FEATURE_BUCKETS as f32;
    for bucket in 0..FEATURE_BUCKETS {
        let hash = fnv1a64_continue(base, &[bucket as u8]);
        let index = (hash % EMBEDDING_DIM as u64) as usize;
        let sign = if (hash >> 63) == 0 { 1.0 } else { -1.0 };
        vector[index] += sign * share;
    }
}

/// Hash `text` into a unit-length 384-d vector.
///
/// Unigrams carry weight 1, adjacent bigrams 0.5. The same text always produces the same vector.
/// Empty/wordless text yields the zero vector (and the vector route is then unavailable for that
/// query; it is not treated as a perfect match).
pub fn hash_embedding_384(text: &str) -> [f32; EMBEDDING_DIM] {
    let tokens = tokens(text);
    let mut vector = [0.0_f32; EMBEDDING_DIM];
    for token in &tokens {
        add_feature(&mut vector, &format!("u:{token}"), 1.0);
    }
    for pair in tokens.windows(2) {
        add_feature(&mut vector, &format!("b:{}:{}", pair[0], pair[1]), 0.5);
    }
    let norm = vector
        .iter()
        .map(|value| f64::from(*value) * f64::from(*value))
        .sum::<f64>()
        .sqrt();
    if norm > 0.0 {
        for value in &mut vector {
            *value = (f64::from(*value) / norm) as f32;
        }
    }
    vector
}

/// True when `vector` carries no direction (wordless text, or an unset placeholder). Such a
/// vector has no cosine with anything and must never be treated as a match.
pub fn is_zero_vector(vector: &[f32]) -> bool {
    vector.iter().all(|value| *value == 0.0)
}

/// True when a vector can be written to and searched through sqlite-vec.
pub fn is_valid_embedding(vector: &[f32]) -> bool {
    vector.len() == EMBEDDING_DIM && vector.iter().all(|value| value.is_finite())
}

/// Quantize one vector into the little-endian f32 blob sqlite-vec expects.
pub fn vector_blob(vector: &[f32]) -> Result<Vec<u8>, String> {
    if !is_valid_embedding(vector) {
        return Err(format!(
            "embedding must contain exactly {EMBEDDING_DIM} finite f32 values"
        ));
    }
    let mut blob = Vec::with_capacity(EMBEDDING_DIM * std::mem::size_of::<f32>());
    for value in vector {
        blob.extend_from_slice(&value.to_le_bytes());
    }
    Ok(blob)
}

/// Parse a sqlite-vec little-endian f32 blob back into 384 values; `None` for any other shape.
pub fn vector_from_blob(blob: &[u8]) -> Option<[f32; EMBEDDING_DIM]> {
    if blob.len() != EMBEDDING_DIM * std::mem::size_of::<f32>() {
        return None;
    }
    let mut vector = [0.0_f32; EMBEDDING_DIM];
    for (slot, bytes) in vector.iter_mut().zip(blob.chunks_exact(4)) {
        *slot = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    }
    Some(vector)
}

/// Cosine similarity of two 384-d vectors in `[-1, 1]`, accumulated in f64. Zero when either
/// vector has zero magnitude (the angle is undefined) or a value is non-finite.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != EMBEDDING_DIM || b.len() != EMBEDDING_DIM {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (x, y) in a.iter().zip(b) {
        let x = f64::from(*x);
        let y = f64::from(*y);
        if !x.is_finite() || !y.is_finite() {
            return 0.0;
        }
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    (dot / (norm_a * norm_b).sqrt()).clamp(-1.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_embedding_is_deterministic_normalized_and_unique_per_text() {
        let a = hash_embedding_384("Stet graph core");
        let b = hash_embedding_384("stet graph core");
        let c = hash_embedding_384("unrelated words");
        assert_eq!(a, b);
        assert_ne!(a, c);
        let norm: f32 = a.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4, "norm={norm}");
        assert!(is_valid_embedding(&a));
        assert_eq!(vector_blob(&a).unwrap().len(), 384 * 4);
    }

    #[test]
    fn empty_text_is_zero_and_invalid_lengths_fail() {
        assert_eq!(hash_embedding_384("!!!"), [0.0; EMBEDDING_DIM]);
        assert!(!is_valid_embedding(&[0.0; 3]));
        assert!(vector_blob(&[0.0; 3]).is_err());
    }

    #[test]
    fn blobs_round_trip_and_cosine_is_one_only_for_parallel_vectors() {
        let a = hash_embedding_384("alpha visible content");
        let b = hash_embedding_384("unrelated filler text");
        let blob = vector_blob(&a).unwrap();
        assert_eq!(vector_from_blob(&blob), Some(a));
        assert_eq!(vector_from_blob(&blob[..8]), None);
        assert!((cosine_similarity(&a, &a) - 1.0).abs() < 1e-6);
        // A one-token query against a three-token document: the shared unigram carries the whole
        // dot product, so the cosine is 1/sqrt(3 + 2*0.25) — independent of FEATURE_BUCKETS.
        let q = hash_embedding_384("alpha");
        let expected = 1.0 / (3.0_f64 + 2.0 * 0.25).sqrt();
        assert!(
            (cosine_similarity(&q, &a) - expected).abs() < 1e-3,
            "{}",
            cosine_similarity(&q, &a)
        );
        assert_eq!(
            cosine_similarity(&q, &b),
            0.0,
            "unrelated text shares no feature"
        );
        assert_eq!(cosine_similarity(&q, &[0.0; EMBEDDING_DIM]), 0.0);
        assert!(is_zero_vector(&hash_embedding_384("!!!")));
    }
}
