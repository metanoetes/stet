//! `stet-core/v1` and `stet-trace/v1` wire protocol, transport codecs, and *Genesis Census v1*.
//!
//! - [`jcs`]: Strict RFC 8785 JSON Canonicalization Scheme and domain-separated SHA-256 digests.
//! - [`wire`]: Storage-agnostic `Node`, `Arrow`, `Delegation`, and `Attestation` records.
//! - [`trace`]: Privacy-preserving `stet-trace/v1` authorship provenance and binary Merkle proofs.
//! - [`jsonl`]: Layer A `.stet.jsonl` export/import behind the recursive `effective_visibility` gate.
//! - [`nostr`]: Layer B NIP-01 Nostr event projection and relay WebSocket frames.
//! - [`census`]: Enzymatic Census primitive and the 30-prompt *Genesis Census v1* onboarding pack.

pub mod census;
pub mod jcs;
pub mod jsonl;
pub mod nostr;
pub mod trace;
pub mod wire;

pub use census::{
    diff_census_jsonl, genesis_census_actor_pubkey, genesis_census_catalog,
    genesis_census_secret_key, CensusAgreement, CensusAnswerMode, CensusAnswerOutcome,
    CensusAnswerRequest, CensusDiffReport, CensusDivergence, CensusForkDiff, CensusOptionState,
    CensusPreference, CensusPromptState, CensusState, CensusSynthesisOpportunity, CensusUserVote,
    CredoFormat, GenesisPromptSpec, RenderedCredo, GENESIS_CENSUS_CREATED_AT, GENESIS_CENSUS_ID,
    GENESIS_CENSUS_TITLE, GENESIS_CENSUS_VERSION,
};
pub use jcs::{canonical_digest, canonical_id, cmp_utf16, format_es6_f64, jcs_bytes, jcs_string};
pub use jsonl::{parse_and_verify_jsonl, ExportBundle, ImportReport};
pub use nostr::{
    compute_nostr_event_id, nostr_event_digest, nostr_to_wire, sign_nostr_event,
    verify_nostr_event, wire_to_nostr, NostrEvent, NostrFilter, RelayClientFrame, RelayServerFrame,
    NOSTR_KIND_STET_ARROW, NOSTR_KIND_STET_ATTESTATION, NOSTR_KIND_STET_DELEGATION,
    NOSTR_KIND_STET_NODE,
};
pub use trace::{
    extract_trace_commitment, node_authorship_tier, prove_trace_leaf, trace_branch_digest,
    trace_leaf_digest, trace_merkle_root, trace_merkle_root_hex, verify_trace_proof,
    AuthorshipTier, TraceCommitment, TraceInclusionProof, TraceLeaf, TRACE_BRANCH_DOMAIN_V1,
    TRACE_LEAF_DOMAIN_V1, TRACE_SCHEMA_V1,
};
pub use wire::{
    verify_attestation, verify_delegation, verify_wire_arrow, verify_wire_envelope,
    verify_wire_node, AttestationRecord, AttestationStanding, DelegationRecord, WireArrow,
    WireEnvelope, WireNode, DOMAIN_ARROW_V1, DOMAIN_ATTESTATION_V1, DOMAIN_DELEGATION_V1,
    DOMAIN_NODE_V1, STET_WIRE_VERSION_V1,
};
