//! Authorship trace provenance (`stet-trace/v1` — `signed` vs. `traced`) and selective-disclosure
//! binary SHA-256 Merkle inclusion proofs.
//!
//! Raw keystroke timings, pauses, and deleted drafts remain strictly local inside the SQLCipher
//! vault. When settling or answering from an instrumented composer, a node may carry an immutable
//! [`TraceCommitment`] under `meta.trace` committing to the binary SHA-256 Merkle root of ordered
//! [`TraceLeaf`] records, enabling selective inclusion proofs without exposing raw edit history.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::model::Node;
use super::signing::domain_content_id;
use crate::store::StoreError;

/// Frozen schema tag for `stet-trace/v1` commitments under `meta.trace`.
pub const TRACE_SCHEMA_V1: &str = "stet.trace.v1";
/// Domain tag for Merkle leaf digests.
pub const TRACE_LEAF_DOMAIN_V1: &str = "stet.trace.leaf.v1";
/// Domain tag for internal binary Merkle branches.
pub const TRACE_BRANCH_DOMAIN_V1: &str = "stet.trace.branch.v1";

/// First-class authorship provenance tier on a v8 [`Node`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AuthorshipTier {
    /// Baseline cryptographic signature without editor-trace commitment.
    Signed,
    /// Cryptographic signature carrying a valid `stet.trace.v1` commitment in `meta.trace`.
    Traced,
}

impl AuthorshipTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            AuthorshipTier::Signed => "signed",
            AuthorshipTier::Traced => "traced",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "signed" => Some(AuthorshipTier::Signed),
            "traced" => Some(AuthorshipTier::Traced),
            _ => None,
        }
    }
}

impl std::fmt::Display for AuthorshipTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for AuthorshipTier {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AuthorshipTier {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        AuthorshipTier::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown AuthorshipTier `{text}`")))
    }
}

/// One local burst/edit leaf committed into a `stet.trace.v1` Merkle root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceLeaf {
    pub seq: u64,
    pub timestamp_ms: i64,
    pub chars_inserted: u32,
    pub chars_deleted: u32,
    pub pasted: bool,
    pub head_hash: String,
}

/// Privacy-preserving composition commitment embedded under `meta.trace` on `traced` nodes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceCommitment {
    pub schema: String,
    pub edit_span_ms: i64,
    pub burst_count: u32,
    pub revision_count: u32,
    pub paste_ratio: f64,
    pub trace_root_hash: String,
}

impl TraceCommitment {
    /// Round `paste_ratio` to 4 decimal places so float formatting is deterministic across JCS
    /// implementations.
    pub fn round_paste_ratio(ratio: f64) -> f64 {
        (ratio * 10_000.0).round() / 10_000.0
    }

    /// Validate fields and normalize `paste_ratio` to 4 decimal places.
    pub fn normalized(mut self) -> Result<Self, StoreError> {
        if self.schema != TRACE_SCHEMA_V1 {
            return Err(StoreError::InvalidInput(format!(
                "trace commitment schema must be `{TRACE_SCHEMA_V1}`, got `{}`",
                self.schema
            )));
        }
        if self.edit_span_ms < 0 {
            return Err(StoreError::InvalidInput(
                "trace edit_span_ms must be >= 0".into(),
            ));
        }
        if !self.paste_ratio.is_finite() || !(0.0..=1.0).contains(&self.paste_ratio) {
            return Err(StoreError::InvalidInput(
                "trace paste_ratio must be a finite number in [0.0, 1.0]".into(),
            ));
        }
        if !is_hex64(&self.trace_root_hash) {
            return Err(StoreError::InvalidInput(
                "trace_root_hash must be 64 lowercase hex characters".into(),
            ));
        }
        self.paste_ratio = Self::round_paste_ratio(self.paste_ratio);
        Ok(self)
    }

    /// Check whether a deserialized commitment satisfies `stet.trace.v1` structural invariants.
    pub fn is_valid(&self) -> bool {
        self.schema == TRACE_SCHEMA_V1
            && self.edit_span_ms >= 0
            && self.paste_ratio.is_finite()
            && (0.0..=1.0).contains(&self.paste_ratio)
            && is_hex64(&self.trace_root_hash)
    }

    /// Build a normalized [`TraceCommitment`] directly from ordered [`TraceLeaf`] records.
    pub fn from_leaves(
        leaves: &[TraceLeaf],
        revision_count: u32,
    ) -> Result<TraceCommitment, StoreError> {
        if leaves.is_empty() {
            return Err(StoreError::InvalidInput(
                "cannot build trace commitment from empty leaves".into(),
            ));
        }
        let root = trace_merkle_root_hex(leaves)?;
        let min_ts = leaves.iter().map(|l| l.timestamp_ms).min().unwrap_or(0);
        let max_ts = leaves.iter().map(|l| l.timestamp_ms).max().unwrap_or(0);
        let total_inserted: u64 = leaves.iter().map(|l| u64::from(l.chars_inserted)).sum();
        let pasted_inserted: u64 = leaves
            .iter()
            .filter(|l| l.pasted)
            .map(|l| u64::from(l.chars_inserted))
            .sum();
        let raw_ratio = if total_inserted == 0 {
            0.0
        } else {
            pasted_inserted as f64 / total_inserted as f64
        };
        TraceCommitment {
            schema: TRACE_SCHEMA_V1.to_owned(),
            edit_span_ms: (max_ts - min_ts).max(0),
            burst_count: u32::try_from(leaves.len()).unwrap_or(u32::MAX),
            revision_count,
            paste_ratio: Self::round_paste_ratio(raw_ratio),
            trace_root_hash: root,
        }
        .normalized()
    }
}

/// Selective-disclosure Merkle inclusion proof for a single [`TraceLeaf`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceInclusionProof {
    pub leaf: TraceLeaf,
    pub leaf_index: usize,
    pub total_leaves: usize,
    /// `(is_right, sibling_hash_hex)` from bottom leaf level to root.
    pub siblings: Vec<(bool, String)>,
}

/// Domain-separated SHA-256 digest of a [`TraceLeaf`].
pub fn trace_leaf_digest(leaf: &TraceLeaf) -> [u8; 32] {
    let val = serde_json::to_value(leaf).expect("TraceLeaf serializes to JSON");
    domain_content_id(TRACE_LEAF_DOMAIN_V1, &val)
}

/// Domain-separated SHA-256 digest of an internal Merkle branch:
/// `SHA-256(b"stet.trace.branch.v1\0" || left || right)`.
pub fn trace_branch_digest(left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(TRACE_BRANCH_DOMAIN_V1.as_bytes());
    hasher.update(b"\0");
    hasher.update(left);
    hasher.update(right);
    hasher.finalize().into()
}

/// Compute the 32-byte binary Merkle root over non-empty [`TraceLeaf`] records.
///
/// At any level with an odd count, trailing unpaired nodes promote directly to the next level
/// without self-duplication, preventing second-preimage ambiguity while keeping proofs exact.
pub fn trace_merkle_root(leaves: &[TraceLeaf]) -> Result<[u8; 32], StoreError> {
    if leaves.is_empty() {
        return Err(StoreError::InvalidInput(
            "trace Merkle tree requires at least one leaf".into(),
        ));
    }
    let mut level: Vec<[u8; 32]> = leaves.iter().map(trace_leaf_digest).collect();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        let mut i = 0;
        while i < level.len() {
            if i + 1 < level.len() {
                next.push(trace_branch_digest(&level[i], &level[i + 1]));
            } else {
                next.push(level[i]);
            }
            i += 2;
        }
        level = next;
    }
    Ok(level[0])
}

/// Compute the 64-hex binary Merkle root over non-empty [`TraceLeaf`] records.
pub fn trace_merkle_root_hex(leaves: &[TraceLeaf]) -> Result<String, StoreError> {
    Ok(hex::encode(trace_merkle_root(leaves)?))
}

/// Construct a [`TraceInclusionProof`] for `leaves[leaf_index]`.
pub fn prove_trace_leaf(
    leaves: &[TraceLeaf],
    leaf_index: usize,
) -> Result<TraceInclusionProof, StoreError> {
    if leaves.is_empty() {
        return Err(StoreError::InvalidInput(
            "trace leaves must not be empty".into(),
        ));
    }
    if leaf_index >= leaves.len() {
        return Err(StoreError::InvalidInput(format!(
            "leaf_index {leaf_index} out of bounds for {} leaves",
            leaves.len()
        )));
    }
    let mut siblings = Vec::new();
    let mut level: Vec<[u8; 32]> = leaves.iter().map(trace_leaf_digest).collect();
    let mut idx = leaf_index;
    while level.len() > 1 {
        if idx.is_multiple_of(2) {
            if idx + 1 < level.len() {
                siblings.push((true, hex::encode(level[idx + 1])));
            }
        } else {
            siblings.push((false, hex::encode(level[idx - 1])));
        }
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        let mut i = 0;
        while i < level.len() {
            if i + 1 < level.len() {
                next.push(trace_branch_digest(&level[i], &level[i + 1]));
            } else {
                next.push(level[i]);
            }
            i += 2;
        }
        idx /= 2;
        level = next;
    }
    Ok(TraceInclusionProof {
        leaf: leaves[leaf_index].clone(),
        leaf_index,
        total_leaves: leaves.len(),
        siblings,
    })
}

/// Verify a [`TraceInclusionProof`] against an expected 64-hex `trace_root_hash`.
pub fn verify_trace_proof(proof: &TraceInclusionProof, expected_root_hash: &str) -> bool {
    if !is_hex64(expected_root_hash)
        || proof.total_leaves == 0
        || proof.leaf_index >= proof.total_leaves
    {
        return false;
    }
    let mut current = trace_leaf_digest(&proof.leaf);
    let mut idx = proof.leaf_index;
    let mut level_len = proof.total_leaves;
    let mut cursor = 0usize;

    while level_len > 1 {
        if idx.is_multiple_of(2) {
            if idx + 1 < level_len {
                let Some((is_right, sib_hex)) = proof.siblings.get(cursor) else {
                    return false;
                };
                if !*is_right || !is_hex64(sib_hex) {
                    return false;
                }
                let Ok(bytes) = hex::decode(sib_hex) else {
                    return false;
                };
                let Ok(right): Result<[u8; 32], _> = bytes.try_into() else {
                    return false;
                };
                current = trace_branch_digest(&current, &right);
                cursor += 1;
            }
        } else {
            let Some((is_right, sib_hex)) = proof.siblings.get(cursor) else {
                return false;
            };
            if *is_right || !is_hex64(sib_hex) {
                return false;
            }
            let Ok(bytes) = hex::decode(sib_hex) else {
                return false;
            };
            let Ok(left): Result<[u8; 32], _> = bytes.try_into() else {
                return false;
            };
            current = trace_branch_digest(&left, &current);
            cursor += 1;
        }
        idx /= 2;
        level_len = level_len.div_ceil(2);
    }

    cursor == proof.siblings.len() && hex::encode(current) == expected_root_hash
}

/// Extract a valid [`TraceCommitment`] from `node.meta_json` (`meta.trace`), if present.
pub fn extract_trace_commitment(node: &Node) -> Option<TraceCommitment> {
    let parsed: Value = serde_json::from_str(&node.meta_json).ok()?;
    let trace_val = parsed.as_object()?.get("trace")?.clone();
    let commitment: TraceCommitment = serde_json::from_value(trace_val).ok()?;
    commitment.normalized().ok()
}

/// Determine a node's [`AuthorshipTier`] (`Traced` when a valid `stet.trace.v1` commitment is
/// signed under `meta.trace`, `Signed` otherwise).
pub fn node_authorship_tier(node: &Node) -> AuthorshipTier {
    if extract_trace_commitment(node).is_some() {
        AuthorshipTier::Traced
    } else {
        AuthorshipTier::Signed
    }
}

fn is_hex64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
