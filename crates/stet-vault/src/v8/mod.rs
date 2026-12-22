//! The v8 vault: typed graph core (`nodes` / `arrows` / `arrow_witnesses`), one mutable text
//! scratchpad (`live_projections`), key identity, and the one-way v7 → v8 migration.
//!
//! This module is additive. It reuses the v7 store's machinery without changing it: the same
//! [`Key`] injection and SQLCipher unlock/pragmas, the same single writer thread and
//! [`DurableAck`] (an ack is returned only after `COMMIT` under `synchronous=FULL`), and the same
//! [`StoreError`]. The v7 [`crate::store::Vault`] keeps compiling and passing unchanged; after
//! migration the `v7_*` tables are an encrypted archive that nothing in v8 reads or writes.
//!
//! **Open** ([`Vault::open`] / [`Vault::open_in_memory`]): unlock → locked pragmas →
//! by `PRAGMA user_version`: `8` verifies; `7` migrates atomically; `0` creates v8 only if the
//! file has no user objects; anything else fails closed (a file still on the v1–6 chain must be
//! opened once with the v7 [`crate::store::Vault`] to reach 7). Then the root identity is
//! created once if absent. Only then is the connection moved onto the writer thread.
//!
//! **Identity** is silent: a 24-word BIP-39 phrase and secp256k1 root keypair are generated on
//! first open and stored only inside the encrypted file. [`Vault::export_recovery_phrase`] is the
//! single explicit way out. No first-launch UI.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::store::{DurableAck, Key, PragmaState, StoreError};

pub mod daemon;
pub mod embedding;
pub mod identity;
pub mod mcp_tools;
pub mod model;
pub mod protocol;
pub mod retrieval;
pub mod schema;
pub mod signing;
mod writer;

use schema::{apply_pragmas, read_pragma_state, set_busy_timeout, unlock};
use writer::Writer;

pub use identity::RootEntropy;
pub use mcp_tools::{
    ensure_mcp_tables, CognitiveProfile, CognitiveProfileRequest, FrictionEvents, FrictionRequest,
    LineageRequest, MarginCardAction, MarginCardOutcome, MarginCardProposal, McpToolError,
    NewMarginCardProposal, NodeLineage, ProfileScope, Superposition, SuperpositionRequest,
    TasteProfile, TimeWindow,
};
pub use model::{
    Actor, Arrow, ArrowRole, ArrowStatus, ArrowType, ArrowWitness, AuthorRole, KeyOrigin,
    LiveProjection, NewArrow, NewArrowWitness, NewLiveProjection, NewNode, Node, NodeKind,
    ProjectionKind, Visibility,
};
pub use protocol::{
    canonical_digest, canonical_id, compute_nostr_event_id, diff_census_jsonl,
    extract_trace_commitment, genesis_census_actor_pubkey, genesis_census_catalog, jcs_bytes,
    jcs_string, node_authorship_tier, nostr_to_wire, parse_and_verify_jsonl, prove_trace_leaf,
    sign_nostr_event, trace_merkle_root, trace_merkle_root_hex, verify_attestation,
    verify_delegation, verify_nostr_event, verify_trace_proof, verify_wire_arrow,
    verify_wire_envelope, verify_wire_node, wire_to_nostr, AttestationRecord, AttestationStanding,
    AuthorshipTier, CensusAgreement, CensusAnswerMode, CensusAnswerOutcome, CensusAnswerRequest,
    CensusDiffReport, CensusDivergence, CensusForkDiff, CensusOptionState, CensusPreference,
    CensusPromptState, CensusState, CensusSynthesisOpportunity, CensusUserVote, CredoFormat,
    DelegationRecord, ExportBundle, GenesisPromptSpec, ImportReport, NostrEvent, NostrFilter,
    RelayClientFrame, RelayServerFrame, RenderedCredo, TraceCommitment, TraceInclusionProof,
    TraceLeaf, WireArrow, WireEnvelope, WireNode,
};
pub use schema::{MigrationReport, SCHEMA_VERSION_V7, SCHEMA_VERSION_V8};

/// Unix epoch milliseconds, or `0` if the clock is before the epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// One row of the `actor_derivations` ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivationRecord {
    /// The operator (root) pubkey.
    pub operator_key: String,
    /// The child's role.
    pub author_role: AuthorRole,
    /// The label the child was minted under.
    pub label: String,
    /// The stable derivation index (not a secret).
    pub deriv_index: i64,
    /// The child's 64-hex x-only pubkey.
    pub child_pubkey: String,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// Request to settle a document's live scratchpad into immutable nodes.
///
/// `block_ids` selects which `(doc_id, block_id)` rows to settle; an empty list settles every
/// live block of the document. A named block that has no live row is refused, so a settle is
/// always all-or-nothing and never silently partial.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettleRequest {
    /// The document node; must exist.
    pub doc_id: String,
    /// The blocks to settle; empty means all of them.
    #[serde(default)]
    pub block_ids: Vec<String>,
    /// Optional `stet.trace.v1` authorship trace commitment attached under `meta.trace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<TraceCommitment>,
}

/// One live block after settle: the immutable node minted from it and its `contains` arrow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledBlock {
    /// The settled `(doc_id, block_id)` key's block half.
    pub block_id: String,
    /// The new immutable node (`kind = block`, `parent_id = doc_id`).
    pub node_id: String,
    /// The canon `contains` arrow from the document to the node.
    pub arrow_id: String,
    /// The projection's head digest as stored on the scratchpad.
    pub projection_head_hash: String,
    /// The canonical head identity of the minted node (`meta_json.head_hash`).
    pub head_hash: String,
    /// The canonical heads of the minted node (`meta_json.heads`).
    pub heads: Vec<String>,
}

/// The result of one settle transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettleOutcome {
    /// The document that was settled.
    pub doc_id: String,
    /// The blocks settled, in `block_id` order.
    pub settled: Vec<SettledBlock>,
    /// Live blocks of the document still on the scratchpad after the settle.
    pub remaining: usize,
}

/// An open v8 encrypted vault. Dropping it drains queued writes, stops the writer thread, and
/// closes the SQLCipher connection; [`Vault::close`] does the same with an explicit error.
pub struct Vault {
    writer: Writer,
}

// ---- open / close ------------------------------------------------------------------------

fn user_objects(conn: &Connection) -> Result<i64, StoreError> {
    Ok(conn.query_row(
        "SELECT count(*) FROM sqlite_master \
         WHERE type IN ('table','index','trigger','view') AND name NOT LIKE 'sqlite_%'",
        [],
        |row| row.get(0),
    )?)
}

/// Create the root identity once, inside one transaction. Returns the root pubkey.
fn ensure_root_identity(
    conn: &mut Connection,
    entropy: Option<RootEntropy>,
) -> Result<String, StoreError> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT root_pubkey FROM vault_identity WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(pubkey) = existing {
        return Ok(pubkey);
    }
    let entropy = match entropy {
        Some(entropy) => entropy,
        None => identity::generate_entropy()?,
    };
    let material = identity::derive_root(&entropy)?;
    let created_at = now_ms();
    let tx = conn.transaction()?;
    let already: Option<String> = tx
        .query_row(
            "SELECT root_pubkey FROM vault_identity WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(pubkey) = already {
        return Ok(pubkey);
    }
    tx.execute(
        "INSERT INTO actors(pubkey, author_role, key_origin, operator_key, display_name, created_at) \
         VALUES (?1, 'human', 'root_secp256k1', NULL, 'root', ?2)",
        params![material.pubkey_hex, created_at],
    )?;
    tx.execute(
        "INSERT INTO vault_identity(id, mnemonic, seed, root_pubkey, created_at) \
         VALUES (1, ?1, ?2, ?3, ?4)",
        params![
            material.mnemonic,
            material.seed.as_slice(),
            material.pubkey_hex,
            created_at
        ],
    )?;
    tx.commit()?;
    Ok(material.pubkey_hex)
}

/// Common connection setup for file and in-memory vaults.
fn configure(
    conn: &mut Connection,
    key: &Key,
    file_backed: bool,
    entropy: Option<RootEntropy>,
) -> Result<(), StoreError> {
    set_busy_timeout(conn)?;
    unlock(conn, key)?;
    apply_pragmas(conn, file_backed)?;
    schema::ensure_sqlite_vec(conn)?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    match version {
        SCHEMA_VERSION_V8 => {
            schema::ensure_signature_columns(conn)?;
            schema::verify_schema(conn)?;
        }
        SCHEMA_VERSION_V7 => {
            schema::migrate_v7_to_v8(conn)?;
        }
        0 => {
            if user_objects(conn)? != 0 {
                return Err(StoreError::UnversionedSchema);
            }
            schema::create_v8(conn)?;
        }
        found => {
            return Err(StoreError::SchemaVersion {
                found,
                expected: SCHEMA_VERSION_V8,
            });
        }
    }
    ensure_root_identity(conn, entropy)?;
    schema::verify_schema(conn)?;
    Ok(())
}

impl Vault {
    /// Open (creating if absent) the encrypted v8 database at `path` with the injected key.
    ///
    /// A v7 file is migrated in place, atomically. First open generates the root identity from OS
    /// entropy; nothing is prompted, logged, or written outside the SQLCipher file.
    pub fn open(path: impl AsRef<Path>, key: Key) -> Result<Self, StoreError> {
        schema::register_sqlite_vec();
        Self::open_inner(Some(path.as_ref()), key, None, true)
    }

    /// Open an in-memory v8 database with the same key/pragmas/schema (no WAL).
    pub fn open_in_memory(key: Key) -> Result<Self, StoreError> {
        schema::register_sqlite_vec();
        Self::open_inner(None, key, None, false)
    }

    /// [`Vault::open`] with injected root entropy. Test-only: it keeps tests off OS randomness.
    #[doc(hidden)]
    pub fn open_with_entropy(
        path: impl AsRef<Path>,
        key: Key,
        entropy: RootEntropy,
    ) -> Result<Self, StoreError> {
        schema::register_sqlite_vec();
        Self::open_inner(Some(path.as_ref()), key, Some(entropy), true)
    }

    /// [`Vault::open_in_memory`] with injected root entropy. Test-only.
    #[doc(hidden)]
    pub fn open_in_memory_with_entropy(key: Key, entropy: RootEntropy) -> Result<Self, StoreError> {
        schema::register_sqlite_vec();
        Self::open_inner(None, key, Some(entropy), false)
    }

    fn open_inner(
        path: Option<&Path>,
        key: Key,
        entropy: Option<RootEntropy>,
        file_backed: bool,
    ) -> Result<Self, StoreError> {
        let mut conn = match path {
            Some(path) => Connection::open(path)?,
            None => Connection::open_in_memory()?,
        };
        configure(&mut conn, &key, file_backed, entropy)?;
        Ok(Vault {
            writer: Writer::spawn(conn),
        })
    }

    /// Drain queued writes, stop and join the writer thread, and close the connection.
    pub fn close(mut self) -> Result<(), StoreError> {
        self.writer.shutdown()
    }

    /// The schema version this build emits and accepts.
    pub const fn expected_schema_version() -> i64 {
        SCHEMA_VERSION_V8
    }

    /// `PRAGMA user_version` on the writer connection.
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        self.writer
            .read(|conn| Ok(conn.query_row("PRAGMA user_version", [], |row| row.get(0))?))
    }

    /// The writer connection's locked pragma state (WAL / FULL / foreign_keys / user_version).
    pub fn pragma_state(&self) -> Result<PragmaState, StoreError> {
        self.writer.read(read_pragma_state)
    }

    /// The linked sqlite-vec version.
    pub fn vec_version(&self) -> Result<String, StoreError> {
        self.writer
            .read(|conn| Ok(conn.query_row("SELECT vec_version()", [], |row| row.get(0))?))
    }

    /// The stored v7 → v8 migration report, if this file was migrated.
    pub fn migration_report(&self) -> Result<Option<MigrationReport>, StoreError> {
        self.writer.read(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT value FROM vault_meta WHERE key = 'migration_report'",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            raw.map(|json| {
                serde_json::from_str(&json)
                    .map_err(|error| StoreError::InvalidStoredValue(error.to_string()))
            })
            .transpose()
        })
    }

    /// Count the rows of every `v7_*` archive table.
    pub fn archive_counts(&self) -> Result<BTreeMap<String, i64>, StoreError> {
        self.writer.read(schema::archive_counts)
    }

    /// Number of `PRAGMA foreign_key_check` violations (0 for a healthy vault).
    pub fn foreign_key_check(&self) -> Result<usize, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare("SELECT count(*) FROM pragma_foreign_key_check")?;
            let n: i64 = stmt.query_row([], |row| row.get(0))?;
            Ok(n.max(0) as usize)
        })
    }

    // ---- identity --------------------------------------------------------------------------

    /// The root actor (`key_origin = root_secp256k1`, `author_role = human`).
    pub fn root_actor(&self) -> Result<Actor, StoreError> {
        self.writer.read(|conn| {
            conn.query_row(
                "SELECT a.pubkey, a.author_role, a.key_origin, a.operator_key, a.display_name, a.created_at \
                 FROM actors a JOIN vault_identity v ON v.root_pubkey = a.pubkey WHERE v.id = 1",
                [],
                row_to_actor,
            )
            .map_err(|_| StoreError::Internal("root identity row is missing its actor".into()))
        })
    }

    /// Explicitly reveal the 24-word recovery phrase. The one exit for the phrase; callers
    /// surface it only in an explicit Settings action.
    pub fn export_recovery_phrase(&self) -> Result<String, StoreError> {
        self.writer.read(|conn| {
            Ok(conn.query_row(
                "SELECT mnemonic FROM vault_identity WHERE id = 1",
                [],
                |row| row.get(0),
            )?)
        })
    }

    /// Mint (or return the already-minted) child actor for `(role, label)` under the root.
    ///
    /// Idempotent per `(operator, role, label)`: the first call takes the smallest unused
    /// derivation index, later calls return that same actor. Only proposing roles
    /// (`bot`, `proxy_sim`, `human_accepted_ai`) may be derived; the root is the only `human`.
    pub fn ensure_derived_actor(&self, role: AuthorRole, label: &str) -> Result<Actor, StoreError> {
        let label = label.trim().to_owned();
        if label.is_empty() {
            return Err(StoreError::InvalidInput("label must not be empty".into()));
        }
        if role == AuthorRole::Human {
            return Err(StoreError::InvalidInput(
                "only proposing roles (bot, proxy_sim, human_accepted_ai) may be derived".into(),
            ));
        }
        self.writer.write_value(move |tx| {
            let (operator, seed) = root_seed(tx)?;
            let existing: Option<String> = tx
                .query_row(
                    "SELECT pubkey FROM actors WHERE key_origin = 'derived_child' AND operator_key = ?1 \
                     AND author_role = ?2 AND display_name = ?3 ORDER BY created_at, pubkey LIMIT 1",
                    params![operator, role.as_str(), label],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(pubkey) = existing {
                let actor = actor_in_tx(tx, &pubkey)?
                    .ok_or_else(|| StoreError::Internal("derived actor vanished".into()))?;
                ensure_delegation_record_in_tx(
                    tx,
                    &seed,
                    &operator,
                    &actor.pubkey,
                    role,
                    &label,
                    actor.created_at,
                )?;
                return Ok(actor);
            }
            let next_index: i64 = tx.query_row(
                "SELECT COALESCE(MAX(deriv_index), -1) + 1 FROM actor_derivations \
                 WHERE operator_key = ?1 AND author_role = ?2 AND label = ?3",
                params![operator, role.as_str(), label],
                |row| row.get(0),
            )?;
            let child_pubkey = identity::derive_child_pubkey_hex(
                &seed,
                &operator,
                role,
                &label,
                u32::try_from(next_index).map_err(|_| StoreError::Internal("derivation index overflow".into()))?,
            )?;
            let created_at = now_ms();
            tx.execute(
                "INSERT INTO actors(pubkey, author_role, key_origin, operator_key, display_name, created_at) \
                 VALUES (?1, ?2, 'derived_child', ?3, ?4, ?5)",
                params![child_pubkey, role.as_str(), operator, label, created_at],
            )?;
            tx.execute(
                "INSERT INTO actor_derivations(operator_key, author_role, label, deriv_index, child_pubkey, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![operator, role.as_str(), label, next_index, child_pubkey, created_at],
            )?;
            ensure_delegation_record_in_tx(
                tx,
                &seed,
                &operator,
                &child_pubkey,
                role,
                &label,
                created_at,
            )?;
            actor_in_tx(tx, &child_pubkey)?
                .ok_or_else(|| StoreError::Internal("derived actor was not inserted".into()))
        })
    }

    /// The pubkey a child would have at `index`, computed from the stored seed. Pure; mints
    /// nothing.
    pub fn derived_actor_pubkey(
        &self,
        role: AuthorRole,
        label: &str,
        index: u32,
    ) -> Result<String, StoreError> {
        let label = label.trim().to_owned();
        self.writer.read(move |conn| {
            let (operator, seed) = root_seed(conn)?;
            identity::derive_child_pubkey_hex(&seed, &operator, role, &label, index)
        })
    }

    /// The derivation ledger, in creation order.
    pub fn derivation_ledger(&self) -> Result<Vec<DerivationRecord>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT operator_key, author_role, label, deriv_index, child_pubkey, created_at \
                 FROM actor_derivations ORDER BY operator_key, author_role, label, deriv_index",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(DerivationRecord {
                    operator_key: row.get(0)?,
                    author_role: AuthorRole::from_stored(&row.get::<_, String>(1)?)
                        .map_err(stored_err)?,
                    label: row.get(2)?,
                    deriv_index: row.get(3)?,
                    child_pubkey: row.get(4)?,
                    created_at: row.get(5)?,
                })
            })?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// Sign a 32-byte digest with the root key (BIP-340). The secret is re-derived from the
    /// stored seed inside the read job and never leaves the writer thread.
    pub fn sign_as_root(&self, message32: &[u8; 32]) -> Result<[u8; 64], StoreError> {
        let message32 = *message32;
        self.writer.read(move |conn| {
            let (_, seed) = root_seed(conn)?;
            let secret = identity::root_secret_key(&seed)?;
            Ok(identity::sign_bip340(&secret, &message32))
        })
    }

    // ---- actors ----------------------------------------------------------------------------

    pub fn actor(&self, pubkey: &str) -> Result<Option<Actor>, StoreError> {
        let pubkey = pubkey.to_owned();
        self.writer.read(move |conn| actor_in_tx(conn, &pubkey))
    }

    pub fn list_actors(&self) -> Result<Vec<Actor>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT pubkey, author_role, key_origin, operator_key, display_name, created_at \
                 FROM actors ORDER BY created_at, pubkey",
            )?;
            let rows = stmt.query_map([], row_to_actor)?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    // ---- nodes / arrows / projections / witnesses -------------------------------------------

    pub fn node(&self, id: &str) -> Result<Option<Node>, StoreError> {
        let id = id.to_owned();
        self.writer.read(move |conn| {
            Ok(conn
                .query_row(NODE_SELECT, params![id], row_to_node)
                .optional()?)
        })
    }

    pub fn list_nodes(&self) -> Result<Vec<Node>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {NODE_COLUMNS} FROM nodes ORDER BY created_at, id"
            ))?;
            let rows = stmt.query_map([], row_to_node)?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    pub fn arrow(&self, id: &str) -> Result<Option<Arrow>, StoreError> {
        let id = id.to_owned();
        self.writer.read(move |conn| {
            Ok(conn
                .query_row(ARROW_SELECT, params![id], row_to_arrow)
                .optional()?)
        })
    }

    pub fn list_arrows(&self) -> Result<Vec<Arrow>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {ARROW_COLUMNS} FROM arrows ORDER BY created_at, id"
            ))?;
            let rows = stmt.query_map([], row_to_arrow)?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    pub fn list_witnesses(&self) -> Result<Vec<ArrowWitness>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT content_node_id, arrow_id, survived, session_day, created_at \
                 FROM arrow_witnesses ORDER BY content_node_id, arrow_id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(ArrowWitness {
                    content_node_id: row.get(0)?,
                    arrow_id: row.get(1)?,
                    survived: row.get::<_, i64>(2)? != 0,
                    session_day: row.get(3)?,
                    created_at: row.get(4)?,
                })
            })?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    pub fn list_live_projections(&self) -> Result<Vec<LiveProjection>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT doc_id, block_id, kind, content, head_hash, updated_at \
                 FROM live_projections ORDER BY doc_id, block_id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(LiveProjection {
                    doc_id: row.get(0)?,
                    block_id: row.get(1)?,
                    kind: ProjectionKind::from_stored(&row.get::<_, String>(2)?)
                        .map_err(stored_err)?,
                    content: row.get(3)?,
                    head_hash: row.get(4)?,
                    updated_at: row.get(5)?,
                })
            })?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// The inherited visibility of a node (own state plus every ancestor's), the base of every
    /// export/read gate. `None` when the node does not exist.
    pub fn effective_visibility(&self, node_id: &str) -> Result<Option<Visibility>, StoreError> {
        let node_id = node_id.to_owned();
        self.writer.read(move |conn| {
            let vis: Option<String> = conn
                .query_row(
                    "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
                    params![node_id],
                    |row| row.get(0),
                )
                .optional()?;
            vis.map(|v| Visibility::from_stored(&v)).transpose()
        })
    }

    /// Insert one immutable node. The author's role is copied from `actors` (never trusted from
    /// the caller). `meta_json` is merged with the canonical `head_hash` / `heads`. The FTS row is
    /// written in the same transaction.
    pub fn insert_node(&self, input: NewNode) -> Result<DurableAck, StoreError> {
        self.writer.write(move |tx| insert_node_in_tx(tx, &input))
    }

    /// Insert one arrow. The writer checks role/type agreement, that both endpoints name an
    /// existing node or arrow, that the author exists, and that a proposing role may write only
    /// `proposed`. Status is always written explicitly.
    pub fn insert_arrow(&self, input: NewArrow) -> Result<DurableAck, StoreError> {
        self.writer.write(move |tx| insert_arrow_in_tx(tx, &input))
    }

    /// Upsert one live projection block (`(doc_id, block_id)`); `doc_id` must be a node.
    pub fn upsert_live_projection(
        &self,
        input: NewLiveProjection,
    ) -> Result<DurableAck, StoreError> {
        self.writer.write(move |tx| {
            let doc: Option<String> = tx
                .query_row("SELECT id FROM nodes WHERE id = ?1", params![input.doc_id], |row| row.get(0))
                .optional()?;
            if doc.is_none() {
                return Err(StoreError::PostNotFound(input.doc_id.clone()));
            }
            if input.block_id.trim().is_empty() {
                return Err(StoreError::InvalidInput("block_id must not be empty".into()));
            }
            tx.execute(
                "INSERT INTO live_projections(doc_id, block_id, kind, content, head_hash, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(doc_id, block_id) DO UPDATE SET \
                   kind = excluded.kind, content = excluded.content, \
                   head_hash = excluded.head_hash, updated_at = excluded.updated_at",
                params![
                    input.doc_id,
                    input.block_id,
                    input.kind.as_str(),
                    input.content,
                    input.head_hash,
                    input.updated_at
                ],
            )?;
            Ok(())
        })
    }

    /// Delete one live projection row. Returns whether the row existed. The scratchpad is the
    /// one mutable table, so this is a plain delete; it never touches `nodes` or `arrows`.
    pub fn delete_live_projection(&self, doc_id: &str, block_id: &str) -> Result<bool, StoreError> {
        let doc_id = doc_id.to_owned();
        let block_id = block_id.to_owned();
        self.writer.write_value(move |tx| {
            let deleted = tx.execute(
                "DELETE FROM live_projections WHERE doc_id = ?1 AND block_id = ?2",
                params![doc_id, block_id],
            )?;
            Ok(deleted > 0)
        })
    }

    /// Settle live projection blocks of `request.doc_id` into immutable nodes, in one transaction.
    ///
    /// Each block becomes a new `kind = block` node authored by the root (human) actor with
    /// `parent_id = doc_id`, the document's *effective* visibility (so a `vault_only` document
    /// never mints a readable child), `heads` taken from the projection's `head_hash`, and a
    /// `settled_from` provenance object in `meta_json`. A canon `contains` arrow links the
    /// document to the new node. The settled scratchpad rows are then deleted. Every write goes
    /// through [`insert_node_in_tx`] / [`insert_arrow_in_tx`], so the existing validation,
    /// signing and FTS rules apply and no existing node is ever updated.
    pub fn settle_live_projections(
        &self,
        request: SettleRequest,
    ) -> Result<SettleOutcome, StoreError> {
        self.writer
            .write_value(move |tx| settle_in_tx(tx, &request, now_ms()))
    }

    /// Upsert one witness row on `(content_node_id, arrow_id)`; `survived` may flip.
    pub fn upsert_arrow_witness(&self, input: NewArrowWitness) -> Result<DurableAck, StoreError> {
        self.writer.write(move |tx| {
            let node: Option<String> = tx
                .query_row("SELECT id FROM nodes WHERE id = ?1", params![input.content_node_id], |row| row.get(0))
                .optional()?;
            if node.is_none() {
                return Err(StoreError::PostNotFound(input.content_node_id.clone()));
            }
            let arrow: Option<String> = tx
                .query_row("SELECT id FROM arrows WHERE id = ?1", params![input.arrow_id], |row| row.get(0))
                .optional()?;
            if arrow.is_none() {
                return Err(StoreError::EdgeNotFound(input.arrow_id.clone()));
            }
            if input.session_day.trim().is_empty() {
                return Err(StoreError::InvalidInput("session_day must not be empty".into()));
            }
            tx.execute(
                "INSERT INTO arrow_witnesses(content_node_id, arrow_id, survived, session_day, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(content_node_id, arrow_id) DO UPDATE SET \
                   survived = excluded.survived, session_day = excluded.session_day, \
                   created_at = excluded.created_at",
                params![
                    input.content_node_id,
                    input.arrow_id,
                    input.survived as i64,
                    input.session_day,
                    input.created_at
                ],
            )?;
            Ok(())
        })
    }

    // ---- protocol wire, local UI metadata, delegations, attestations, transports & census -----

    /// Update `nodes.visibility` on an existing node as a local human action without breaking its
    /// BIP-340 signature. Returns the updated [`Node`].
    pub fn set_node_visibility(
        &self,
        node_id: &str,
        visibility: Visibility,
    ) -> Result<Node, StoreError> {
        let node_id = node_id.trim().to_owned();
        if node_id.is_empty() {
            return Err(StoreError::InvalidInput("node_id must not be empty".into()));
        }
        self.writer.write_value(move |tx| {
            let updated = tx.execute(
                "UPDATE nodes SET visibility = ?1 WHERE id = ?2",
                params![visibility.as_str(), node_id],
            )?;
            if updated == 0 {
                return Err(StoreError::PostNotFound(node_id));
            }
            Ok(tx.query_row(NODE_SELECT, params![node_id], row_to_node)?)
        })
    }

    /// Update `meta_json.ui_state` (and `protocol_local_meta`) on an existing node without
    /// invalidating [`signing::verify_node_signature`].
    pub fn set_ui_state(&self, node_id: &str, ui_state: &str) -> Result<Node, StoreError> {
        let node_id = node_id.trim().to_owned();
        let ui_state = ui_state.trim().to_owned();
        if node_id.is_empty() {
            return Err(StoreError::InvalidInput("node_id must not be empty".into()));
        }
        if ui_state.is_empty() {
            return Err(StoreError::InvalidInput(
                "ui_state must not be empty".into(),
            ));
        }
        self.writer
            .write_value(move |tx| update_node_ui_state_in_tx(tx, &node_id, &ui_state))
    }

    /// All stored root-signed [`DelegationRecord`]s in creation order.
    pub fn list_delegations(&self) -> Result<Vec<DelegationRecord>, StoreError> {
        self.writer.read(protocol::jsonl::load_all_delegations)
    }

    /// All stored root-signed [`AttestationRecord`]s in creation order.
    pub fn list_attestations(&self) -> Result<Vec<AttestationRecord>, StoreError> {
        self.writer.read(protocol::jsonl::load_all_attestations)
    }

    /// Mint a root-signed [`AttestationRecord`] over an existing `Arrow` or `Node`, persist it to
    /// `protocol_attestations`, and atomically materialize standing onto local SQLite state.
    pub fn attest_standing(
        &self,
        target_id: &str,
        standing: AttestationStanding,
        valid_until: Option<i64>,
    ) -> Result<AttestationRecord, StoreError> {
        let target_id = target_id.trim().to_owned();
        if target_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "target_id must not be empty".into(),
            ));
        }
        self.writer.write_value(move |tx| {
            let (root_pubkey, seed) = root_seed(tx)?;
            let root_secret = identity::root_secret_key(&seed)?;
            let now = now_ms();

            if let Some(arrow) = arrow_in_tx(tx, &target_id)? {
                if let Some(until) = valid_until {
                    if until <= arrow.valid_from {
                        return Err(StoreError::InvalidInput(
                            "valid_until must be > arrow.valid_from".into(),
                        ));
                    }
                }
                let att = AttestationRecord::sign_new(
                    &root_secret,
                    root_pubkey,
                    target_id,
                    standing,
                    valid_until,
                    now,
                )?;
                protocol::jsonl::insert_attestation_row(tx, &att)?;
                protocol::jsonl::materialize_arrow_attestation(tx, &arrow, standing, valid_until)?;
                return Ok(att);
            }

            let node_exists: Option<String> = tx
                .query_row(
                    "SELECT id FROM nodes WHERE id = ?1",
                    params![target_id],
                    |row| row.get(0),
                )
                .optional()?;
            if node_exists.is_none() {
                return Err(StoreError::InvalidInput(format!(
                    "target `{target_id}` names neither a node nor an arrow"
                )));
            }
            let att = AttestationRecord::sign_new(
                &root_secret,
                root_pubkey,
                target_id.clone(),
                standing,
                valid_until,
                now,
            )?;
            protocol::jsonl::insert_attestation_row(tx, &att)?;
            protocol::jsonl::materialize_node_attestation(tx, &target_id, standing)?;
            Ok(att)
        })
    }

    /// Export a verified `.stet.jsonl` slice ordered deterministically
    /// (`delegations` → `nodes` → `arrows` → `attestations`), enforcing `effective_visibility`.
    pub fn export_jsonl(&self, include_staged: bool) -> Result<ExportBundle, StoreError> {
        self.writer
            .read(move |conn| protocol::jsonl::export_jsonl_in_conn(conn, include_staged))
    }

    /// Verify and import an untrusted peer `.stet.jsonl` stream under `slice_id` (`"peer"` when
    /// blank; `"solo"` is refused).
    pub fn import_peer_jsonl(
        &self,
        slice_id: &str,
        jsonl: &str,
    ) -> Result<ImportReport, StoreError> {
        let slice_id = slice_id.to_owned();
        let jsonl = jsonl.to_owned();
        self.writer
            .write_value(move |tx| protocol::jsonl::import_peer_jsonl_in_tx(tx, &slice_id, &jsonl))
    }

    /// Export all eligible public (or `public | staged`) wire envelopes as signed NIP-01
    /// [`NostrEvent`]s.
    pub fn export_nostr_events(&self, include_staged: bool) -> Result<Vec<NostrEvent>, StoreError> {
        self.writer
            .read(move |conn| protocol::nostr::export_nostr_events_in_conn(conn, include_staged))
    }

    /// Idempotently seed the 30-prompt *Genesis Census v1* catalog and return the current
    /// [`CensusState`].
    pub fn seed_genesis_census(&self) -> Result<CensusState, StoreError> {
        self.writer.write_value(|tx| {
            protocol::census::seed_genesis_census_in_tx(tx)?;
            protocol::census::census_state_in_conn(tx)
        })
    }

    /// Inspect the current *Genesis Census v1* state (`seeded = false` before seeding).
    pub fn census_state(&self) -> Result<CensusState, StoreError> {
        self.writer.read(protocol::census::census_state_in_conn)
    }

    /// Record a signed (or `traced`) user answer (`vote`, `state`, or `fork`) on a *Genesis Census
    /// v1* prompt, auto-seeding the catalog if needed.
    pub fn answer_census(
        &self,
        req: CensusAnswerRequest,
    ) -> Result<CensusAnswerOutcome, StoreError> {
        self.writer
            .write_value(move |tx| protocol::census::answer_census_in_tx(tx, &req))
    }

    /// Render the local human's portable Living Credo in `Markdown`, `Html`, or `Jsonl`, strictly
    /// excluding `vault_only` and `obfuscated` responses.
    pub fn render_living_credo(
        &self,
        format: CredoFormat,
        include_staged: bool,
    ) -> Result<RenderedCredo, StoreError> {
        self.writer.read(move |conn| {
            protocol::census::render_living_credo_in_conn(conn, format, include_staged)
        })
    }
}

// ---- transaction helpers (run on the writer thread) ---------------------------------------

/// Map a stored-vocabulary error into the row-mapping error type.
fn stored_err(error: StoreError) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
}

const ACTOR_SELECT: &str =
    "SELECT pubkey, author_role, key_origin, operator_key, display_name, created_at FROM actors WHERE pubkey = ?1";
pub(crate) const NODE_COLUMNS: &str = "id, kind, author_pubkey, author_role, parent_id, span_start, span_end, content, visibility, publish_after, meta_json, created_at, author_sig";
pub(crate) const NODE_SELECT: &str = "SELECT id, kind, author_pubkey, author_role, parent_id, span_start, span_end, content, visibility, publish_after, meta_json, created_at, author_sig FROM nodes WHERE id = ?1";
pub(crate) const ARROW_COLUMNS: &str = "id, source_id, target_id, role, type, votes, weight, canon_hits, ghost_hits, author_pubkey, status, valid_from, valid_until, meta_json, created_at, author_sig";
pub(crate) const ARROW_SELECT: &str = "SELECT id, source_id, target_id, role, type, votes, weight, canon_hits, ghost_hits, author_pubkey, status, valid_from, valid_until, meta_json, created_at, author_sig FROM arrows WHERE id = ?1";

fn row_to_actor(row: &rusqlite::Row<'_>) -> rusqlite::Result<Actor> {
    Ok(Actor {
        pubkey: row.get(0)?,
        author_role: AuthorRole::from_stored(&row.get::<_, String>(1)?).map_err(stored_err)?,
        key_origin: KeyOrigin::from_stored(&row.get::<_, String>(2)?).map_err(stored_err)?,
        operator_key: row.get(3)?,
        display_name: row.get(4)?,
        created_at: row.get(5)?,
    })
}

fn row_to_node(row: &rusqlite::Row<'_>) -> rusqlite::Result<Node> {
    Ok(Node {
        id: row.get(0)?,
        kind: NodeKind::from_stored(&row.get::<_, String>(1)?).map_err(stored_err)?,
        author_pubkey: row.get(2)?,
        author_role: AuthorRole::from_stored(&row.get::<_, String>(3)?).map_err(stored_err)?,
        parent_id: row.get(4)?,
        span_start: row.get(5)?,
        span_end: row.get(6)?,
        content: row.get(7)?,
        visibility: Visibility::from_stored(&row.get::<_, String>(8)?).map_err(stored_err)?,
        publish_after: row.get(9)?,
        meta_json: row.get(10)?,
        created_at: row.get(11)?,
        author_sig: row.get::<_, Option<Vec<u8>>>(12)?.map(hex::encode),
    })
}

fn row_to_arrow(row: &rusqlite::Row<'_>) -> rusqlite::Result<Arrow> {
    Ok(Arrow {
        id: row.get(0)?,
        source_id: row.get(1)?,
        target_id: row.get(2)?,
        role: ArrowRole::from_stored(&row.get::<_, String>(3)?).map_err(stored_err)?,
        arrow_type: ArrowType::from_stored(&row.get::<_, String>(4)?).map_err(stored_err)?,
        votes: row.get(5)?,
        weight: row.get(6)?,
        canon_hits: row.get(7)?,
        ghost_hits: row.get(8)?,
        author_pubkey: row.get(9)?,
        status: ArrowStatus::from_stored(&row.get::<_, String>(10)?).map_err(stored_err)?,
        valid_from: row.get(11)?,
        valid_until: row.get(12)?,
        meta_json: row.get(13)?,
        created_at: row.get(14)?,
        author_sig: row.get::<_, Option<Vec<u8>>>(15)?.map(hex::encode),
    })
}

fn actor_in_tx(conn: &Connection, pubkey: &str) -> Result<Option<Actor>, StoreError> {
    Ok(conn
        .query_row(ACTOR_SELECT, params![pubkey], row_to_actor)
        .optional()?)
}

/// `(root_pubkey, root_seed)` from the identity row.
pub(crate) fn root_seed(conn: &Connection) -> Result<(String, [u8; 64]), StoreError> {
    let row: Option<(String, Vec<u8>)> = conn
        .query_row(
            "SELECT root_pubkey, seed FROM vault_identity WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (pubkey, seed) =
        row.ok_or_else(|| StoreError::Internal("vault_identity is empty".into()))?;
    let seed: [u8; 64] = seed
        .try_into()
        .map_err(|_| StoreError::InvalidStoredValue("root seed is not 64 bytes".into()))?;
    Ok((pubkey, seed))
}

/// The author's stored role, looked up by pubkey. Actor role is never trusted from a caller.
fn author_role_in_tx(conn: &Connection, pubkey: &str) -> Result<AuthorRole, StoreError> {
    let role: String = conn
        .query_row(
            "SELECT author_role FROM actors WHERE pubkey = ?1",
            params![pubkey],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| StoreError::ActorNotFound(pubkey.to_owned()))?;
    AuthorRole::from_stored(&role)
}

/// Merge an optional caller JSON object into a base object; refuses a non-object.
fn merge_meta(base: serde_json::Value, extra: Option<&str>) -> Result<String, StoreError> {
    let mut meta = match base {
        serde_json::Value::Object(map) => map,
        _ => return Err(StoreError::Internal("meta base is not an object".into())),
    };
    if let Some(extra) = extra {
        let value: serde_json::Value = serde_json::from_str(extra).map_err(|error| {
            StoreError::InvalidInput(format!("meta_json is not valid JSON: {error}"))
        })?;
        match value {
            serde_json::Value::Object(entries) => meta.extend(entries),
            _ => {
                return Err(StoreError::InvalidInput(
                    "meta_json must be a JSON object".into(),
                ))
            }
        }
    }
    serde_json::to_string(&serde_json::Value::Object(meta))
        .map_err(|error| StoreError::Internal(error.to_string()))
}

pub(crate) fn insert_node_in_tx(
    tx: &rusqlite::Transaction<'_>,
    input: &NewNode,
) -> Result<(), StoreError> {
    if input.id.trim().is_empty() {
        return Err(StoreError::InvalidInput("node id must not be empty".into()));
    }
    if input.created_at < 0 {
        return Err(StoreError::InvalidInput("created_at must be >= 0".into()));
    }
    match input.span {
        Some((start, end)) if start >= 0 && end > start => {}
        Some(_) => {
            return Err(StoreError::InvalidInput(
                "span must satisfy 0 <= start < end".into(),
            ))
        }
        None => {}
    }
    if input.publish_after.is_some_and(|p| p < input.created_at) {
        return Err(StoreError::InvalidInput(
            "publish_after must be >= created_at".into(),
        ));
    }
    if let Some(parent) = &input.parent_id {
        let exists: Option<String> = tx
            .query_row(
                "SELECT id FROM nodes WHERE id = ?1",
                params![parent],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(StoreError::PostNotFound(parent.clone()));
        }
    }
    let author_role = author_role_in_tx(tx, &input.author_pubkey)?;
    let canonical = model::canonical_heads(&input.heads);
    let base = serde_json::json!({
        "head_hash": canonical.head_hash,
        "heads": canonical.heads,
    });
    let meta_json = merge_meta(base, input.meta_json.as_deref())?;
    let author_sig = signing::sign_for_actor(
        tx,
        &input.author_pubkey,
        &signing::node_digest_new(input, author_role, &meta_json),
    )?;
    tx.execute(
        "INSERT INTO nodes(id, kind, author_pubkey, author_role, parent_id, span_start, span_end, content, \
                            visibility, publish_after, meta_json, created_at, author_sig) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            input.id,
            input.kind.as_str(),
            input.author_pubkey,
            author_role.as_str(),
            input.parent_id,
            input.span.map(|s| s.0),
            input.span.map(|s| s.1),
            input.content,
            input.visibility.as_str(),
            input.publish_after,
            meta_json,
            input.created_at,
            author_sig.as_slice()
        ],
    )?;
    tx.execute(
        "INSERT INTO nodes_fts(id, content) VALUES (?1, ?2)",
        params![input.id, input.content],
    )?;
    Ok(())
}

/// One `live_projections` row, read inside the settle transaction.
struct LiveRow {
    block_id: String,
    kind: ProjectionKind,
    content: String,
    head_hash: String,
    updated_at: i64,
}

fn live_rows_in_tx(
    tx: &rusqlite::Transaction<'_>,
    doc_id: &str,
) -> Result<Vec<LiveRow>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT block_id, kind, content, head_hash, updated_at FROM live_projections \
         WHERE doc_id = ?1 ORDER BY block_id",
    )?;
    let rows = stmt.query_map(params![doc_id], |row| {
        Ok(LiveRow {
            block_id: row.get(0)?,
            kind: ProjectionKind::from_stored(&row.get::<_, String>(1)?).map_err(stored_err)?,
            content: row.get(2)?,
            head_hash: row.get(3)?,
            updated_at: row.get(4)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(StoreError::from)
}

/// Content-addressed id for a settled block. The same scratchpad row always maps to the same
/// id, while a later row carrying identical text (a new `updated_at`) never collides with the
/// node minted from the earlier one.
fn settle_id(
    prefix: &str,
    doc_id: &str,
    block_id: &str,
    head_hash: &str,
    updated_at: i64,
    content: &str,
) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"\0stet-v8-settle\0");
    for part in [doc_id, block_id, head_hash] {
        hasher.update(part.as_bytes());
        hasher.update(b"\0");
    }
    hasher.update(updated_at.to_le_bytes());
    hasher.update(content.as_bytes());
    format!("{prefix}_{}", &hex::encode(hasher.finalize())[..24])
}

/// The settle transaction: live blocks of one document -> immutable nodes + canon `contains`
/// arrows, then the settled scratchpad rows are deleted. Runs on the writer thread only.
fn settle_in_tx(
    tx: &rusqlite::Transaction<'_>,
    request: &SettleRequest,
    now: i64,
) -> Result<SettleOutcome, StoreError> {
    let doc_id = request.doc_id.trim();
    if doc_id.is_empty() {
        return Err(StoreError::InvalidInput("doc_id must not be empty".into()));
    }
    let document: Option<String> = tx
        .query_row(
            "SELECT id FROM nodes WHERE id = ?1",
            params![doc_id],
            |row| row.get(0),
        )
        .optional()?;
    if document.is_none() {
        return Err(StoreError::PostNotFound(doc_id.to_owned()));
    }
    let normalized_trace = match &request.trace {
        Some(tc) => Some(tc.clone().normalized()?),
        None => None,
    };
    // Inherited privacy: a child of a `vault_only` document is itself `vault_only`, whatever a
    // scratchpad row would say. The view ranks `vault_only > obfuscated > staged > public`.
    let effective: String = tx.query_row(
        "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
        params![doc_id],
        |row| row.get(0),
    )?;
    let visibility = Visibility::from_stored(&effective)?;
    let rows = live_rows_in_tx(tx, doc_id)?;
    let selected: Vec<LiveRow> = if request.block_ids.is_empty() {
        rows
    } else {
        let mut wanted: std::collections::BTreeSet<String> = request
            .block_ids
            .iter()
            .map(|block| block.trim().to_owned())
            .filter(|block| !block.is_empty())
            .collect();
        if wanted.is_empty() {
            return Err(StoreError::InvalidInput(
                "block_ids must name at least one block".into(),
            ));
        }
        let selected = rows
            .into_iter()
            .filter(|row| wanted.remove(&row.block_id))
            .collect::<Vec<_>>();
        if let Some(missing) = wanted.iter().next() {
            return Err(StoreError::InvalidInput(format!(
                "document `{doc_id}` has no live block `{missing}`"
            )));
        }
        selected
    };
    let (root_pubkey, _root_seed) = root_seed(tx)?;
    let mut settled = Vec::with_capacity(selected.len());
    for LiveRow {
        block_id,
        kind,
        content,
        head_hash,
        updated_at,
    } in selected
    {
        // The scratchpad head may carry one digest or a whitespace/comma separated frontier.
        let heads: Vec<String> = head_hash
            .split(|c: char| c.is_whitespace() || c == ',')
            .map(str::trim)
            .filter(|head| !head.is_empty())
            .map(str::to_owned)
            .collect();
        let canonical = model::canonical_heads(&heads);
        let node_id = settle_id("n", doc_id, &block_id, &head_hash, updated_at, &content);
        let arrow_id = settle_id("a", doc_id, &block_id, &head_hash, updated_at, &content);
        let mut meta = serde_json::json!({
            "settled_from": {
                "doc_id": doc_id,
                "block_id": block_id,
                "kind": kind.as_str(),
                "projection_updated_at": updated_at,
                "projection_head_hash": head_hash,
                "non_hex_heads": canonical.non_hex_heads,
            }
        });
        if let Some(tc) = &normalized_trace {
            let trace_val = serde_json::to_value(tc)
                .map_err(|error| StoreError::Internal(error.to_string()))?;
            if let Some(obj) = meta.as_object_mut() {
                obj.insert("trace".to_owned(), trace_val);
            }
        }
        insert_node_in_tx(
            tx,
            &NewNode {
                id: node_id.clone(),
                kind: NodeKind::Block,
                author_pubkey: root_pubkey.clone(),
                parent_id: Some(doc_id.to_owned()),
                span: None,
                content,
                visibility,
                publish_after: None,
                heads: canonical.heads.clone(),
                meta_json: Some(meta.to_string()),
                created_at: now,
            },
        )?;
        insert_arrow_in_tx(
            tx,
            &NewArrow {
                id: arrow_id.clone(),
                source_id: doc_id.to_owned(),
                target_id: node_id.clone(),
                role: ArrowRole::Structural,
                arrow_type: ArrowType::Contains,
                author_pubkey: root_pubkey.clone(),
                status: ArrowStatus::Canon,
                rationale: Some(format!("settled from live projection `{block_id}`")),
                meta_json: None,
                valid_from: now,
                valid_until: None,
                created_at: now,
            },
        )?;
        tx.execute(
            "DELETE FROM live_projections WHERE doc_id = ?1 AND block_id = ?2",
            params![doc_id, block_id],
        )?;
        settled.push(SettledBlock {
            block_id,
            node_id,
            arrow_id,
            projection_head_hash: head_hash,
            head_hash: canonical.head_hash,
            heads: canonical.heads,
        });
    }
    let remaining: i64 = tx.query_row(
        "SELECT count(*) FROM live_projections WHERE doc_id = ?1",
        params![doc_id],
        |row| row.get(0),
    )?;
    Ok(SettleOutcome {
        doc_id: doc_id.to_owned(),
        settled,
        remaining: remaining.max(0) as usize,
    })
}

/// True when adding `source -> target` would make a cycle among non-pruned acyclic-role arrows.
/// A cycle exists exactly when `source` is already reachable from `target`.
pub(crate) fn arrow_would_cycle(
    conn: &Connection,
    source: &str,
    target: &str,
) -> Result<bool, StoreError> {
    if source == target {
        return Ok(true);
    }
    let mut stmt = conn.prepare(
        "SELECT source_id, target_id FROM arrows \
         WHERE status <> 'pruned' AND role IN ('causal','structural','compilation')",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut adjacency: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for row in rows {
        let (from, to) = row?;
        adjacency.entry(from).or_default().push(to);
    }
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut queue: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    queue.push_back(target.to_owned());
    seen.insert(target.to_owned());
    while let Some(node) = queue.pop_front() {
        if node == source {
            return Ok(true);
        }
        if let Some(next) = adjacency.get(&node) {
            for candidate in next {
                if seen.insert(candidate.clone()) {
                    queue.push_back(candidate.clone());
                }
            }
        }
    }
    Ok(false)
}

pub(crate) fn arrow_in_tx(conn: &Connection, id: &str) -> Result<Option<Arrow>, StoreError> {
    Ok(conn
        .query_row(ARROW_SELECT, params![id], row_to_arrow)
        .optional()?)
}

pub(crate) fn insert_arrow_in_tx(
    tx: &rusqlite::Transaction<'_>,
    input: &NewArrow,
) -> Result<(), StoreError> {
    if input.id.trim().is_empty() {
        return Err(StoreError::InvalidInput(
            "arrow id must not be empty".into(),
        ));
    }
    if input.source_id == input.target_id {
        return Err(StoreError::InvalidInput(
            "an arrow may not point at itself".into(),
        ));
    }
    if input.created_at < 0 {
        return Err(StoreError::InvalidInput("created_at must be >= 0".into()));
    }
    if input.valid_until.is_some_and(|u| u <= input.valid_from) {
        return Err(StoreError::InvalidInput(
            "valid_until must be > valid_from".into(),
        ));
    }
    if input.arrow_type.role() != Some(input.role) {
        return Err(StoreError::EdgeConflict(format!(
            "type `{}` is not valid under role `{}`",
            input.arrow_type, input.role
        )));
    }
    // Causal, structural and compilation arrows are DAGs. All three classes share one acyclicity
    // rule here: proposed/active (non-pruned) arrows constrain the new edge, and endpoints may be
    // nodes or other arrows because the whole id namespace is one graph.
    if matches!(
        input.role,
        ArrowRole::Causal | ArrowRole::Structural | ArrowRole::Compilation
    ) && arrow_would_cycle(tx, &input.source_id, &input.target_id)?
    {
        return Err(StoreError::EdgeConflict(format!(
            "arrow {} -> {} would create a cycle in the acyclic Arrow roles",
            input.source_id, input.target_id
        )));
    }
    // Either endpoint may name a node or an arrow; a pointer to nothing is rejected.
    for endpoint in [&input.source_id, &input.target_id] {
        let node: Option<String> = tx
            .query_row(
                "SELECT id FROM nodes WHERE id = ?1",
                params![endpoint],
                |row| row.get(0),
            )
            .optional()?;
        let arrow: Option<String> = tx
            .query_row(
                "SELECT id FROM arrows WHERE id = ?1",
                params![endpoint],
                |row| row.get(0),
            )
            .optional()?;
        if node.is_none() && arrow.is_none() {
            return Err(StoreError::InvalidInput(format!(
                "endpoint `{endpoint}` names neither a node nor an arrow"
            )));
        }
    }
    let author_role = author_role_in_tx(tx, &input.author_pubkey)?;
    if author_role != AuthorRole::Human {
        for endpoint in [&input.source_id, &input.target_id] {
            let hidden: Option<String> = tx
                .query_row(
                    "SELECT effective_visibility FROM node_effective_visibility \
                     WHERE node_id = ?1 AND effective_visibility = 'vault_only'",
                    params![endpoint],
                    |row| row.get(0),
                )
                .optional()?;
            if hidden.is_some() {
                return Err(StoreError::VaultOnly(endpoint.clone()));
            }
        }
    }
    if matches!(author_role, AuthorRole::Bot | AuthorRole::ProxySim)
        && input.status != ArrowStatus::Proposed
    {
        return Err(StoreError::BotEdgeStatusForbidden {
            requested: match input.status {
                ArrowStatus::Canon => "canon",
                ArrowStatus::Pruned => "pruned",
                ArrowStatus::Proposed => "proposed",
            },
        });
    }
    let weight = if input.status == ArrowStatus::Pruned {
        -1.0
    } else {
        1.0
    };
    let base = serde_json::json!({});
    let base = match &input.rationale {
        Some(rationale) => {
            let mut map = serde_json::Map::new();
            map.insert(
                "rationale".into(),
                serde_json::Value::String(rationale.clone()),
            );
            serde_json::Value::Object(map)
        }
        None => base,
    };
    let meta_json = merge_meta(base, input.meta_json.as_deref())?;
    let author_sig = signing::sign_for_actor(
        tx,
        &input.author_pubkey,
        &signing::arrow_digest_new(input, &meta_json),
    )?;
    tx.execute(
        "INSERT INTO arrows(id, source_id, target_id, role, type, weight, author_pubkey, status, \
                            valid_from, valid_until, meta_json, created_at, author_sig) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            input.id,
            input.source_id,
            input.target_id,
            input.role.as_str(),
            input.arrow_type.as_str(),
            weight,
            input.author_pubkey,
            input.status.as_str(),
            input.valid_from,
            input.valid_until,
            meta_json,
            input.created_at,
            author_sig.as_slice()
        ],
    )?;
    // A canonized `supersedes` is the explicit retirement act. Its target keeps its history, but
    // its outgoing assertions stop being active at the new assertion's valid_from. Proposed
    // supersedes arrows (the bot/dormant-note path) do not retire anything until a human canonizes
    // them. Contradiction alone is never treated as invalidation.
    if input.arrow_type == ArrowType::Supersedes && input.status == ArrowStatus::Canon {
        tx.execute(
            "UPDATE arrows SET valid_until = ?1 \
             WHERE source_id = ?2 AND id <> ?3 AND status <> 'pruned' \
               AND valid_from < ?1 AND (valid_until IS NULL OR valid_until > ?1)",
            params![input.valid_from, input.target_id, input.id],
        )?;
    }
    Ok(())
}

fn ensure_delegation_record_in_tx(
    tx: &rusqlite::Transaction<'_>,
    seed: &[u8; 64],
    operator_pubkey: &str,
    child_pubkey: &str,
    author_role: AuthorRole,
    label: &str,
    created_at: i64,
) -> Result<(), StoreError> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM protocol_delegations WHERE child_pubkey = ?1 LIMIT 1",
            params![child_pubkey],
            |row| row.get(0),
        )
        .optional()?;
    if existing.is_some() {
        return Ok(());
    }
    let root_secret = identity::root_secret_key(seed)?;
    let delegation = DelegationRecord::sign_new(
        &root_secret,
        operator_pubkey.to_owned(),
        child_pubkey.to_owned(),
        author_role,
        label.to_owned(),
        created_at,
        None,
    )?;
    let sig_bytes = hex::decode(&delegation.sig)
        .map_err(|_| StoreError::Internal("minted delegation sig is not valid hex".into()))?;
    tx.execute(
        "INSERT OR IGNORE INTO protocol_delegations(id, operator_pubkey, child_pubkey, \
                                                    author_role, label, created_at, expires_at, sig) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            delegation.id,
            delegation.operator_pubkey,
            delegation.child_pubkey,
            delegation.author_role.as_str(),
            delegation.label,
            delegation.created_at,
            delegation.expires_at,
            sig_bytes
        ],
    )?;
    Ok(())
}

pub(crate) fn update_node_ui_state_in_tx(
    tx: &rusqlite::Transaction<'_>,
    node_id: &str,
    ui_state: &str,
) -> Result<Node, StoreError> {
    let raw_meta: Option<String> = tx
        .query_row(
            "SELECT meta_json FROM nodes WHERE id = ?1",
            params![node_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw_meta) = raw_meta else {
        return Err(StoreError::PostNotFound(node_id.to_owned()));
    };
    let parsed: serde_json::Value = serde_json::from_str(&raw_meta)
        .map_err(|e| StoreError::InvalidStoredValue(e.to_string()))?;
    let mut map = match parsed {
        serde_json::Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    map.insert(
        "ui_state".to_owned(),
        serde_json::Value::String(ui_state.to_owned()),
    );
    let updated_meta = serde_json::to_string(&serde_json::Value::Object(map))
        .map_err(|e| StoreError::Internal(e.to_string()))?;
    tx.execute(
        "UPDATE nodes SET meta_json = ?1 WHERE id = ?2",
        params![updated_meta, node_id],
    )?;

    let existing_local: Option<String> = tx
        .query_row(
            "SELECT local_meta_json FROM protocol_local_meta WHERE target_id = ?1",
            params![node_id],
            |row| row.get(0),
        )
        .optional()?;
    let mut local_map = existing_local
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| match v {
            serde_json::Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    local_map.insert(
        "ui_state".to_owned(),
        serde_json::Value::String(ui_state.to_owned()),
    );
    let local_json = serde_json::to_string(&serde_json::Value::Object(local_map))
        .map_err(|e| StoreError::Internal(e.to_string()))?;
    tx.execute(
        "INSERT INTO protocol_local_meta(target_id, local_meta_json, updated_at) \
         VALUES (?1, ?2, ?3) \
         ON CONFLICT(target_id) DO UPDATE SET \
           local_meta_json = excluded.local_meta_json, updated_at = excluded.updated_at",
        params![node_id, local_json, now_ms()],
    )?;

    Ok(tx.query_row(NODE_SELECT, params![node_id], row_to_node)?)
}
