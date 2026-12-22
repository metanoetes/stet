//! `.stet.jsonl` transport codec, visibility-gated slice export, and fail-closed peer import.
//!
//! Layer A of the Stet transport ladder: newline-delimited RFC 8785 JCS `WireEnvelope` records
//! ordered deterministically (`delegations` → `nodes` → `arrows` → `attestations`).

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use super::jcs::jcs_string;
use super::wire::{
    verify_wire_envelope, AttestationRecord, AttestationStanding, DelegationRecord, WireArrow,
    WireEnvelope, WireNode,
};
use crate::store::StoreError;
use crate::v8::model::{ArrowRole, ArrowStatus, ArrowType, AuthorRole};
use crate::v8::{arrow_in_tx, arrow_would_cycle, now_ms, row_to_arrow, row_to_node};

/// Deterministic `.stet.jsonl` export payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportBundle {
    /// Newline-terminated canonical JCS lines (empty string when `record_count == 0`).
    pub jsonl: String,
    /// Total exported records (`delegations + nodes + arrows + attestations`).
    pub record_count: usize,
}

/// Summary of an atomic `import_peer_jsonl` operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub slice_id: String,
    pub imported_nodes: usize,
    pub imported_arrows: usize,
    pub imported_delegations: usize,
    pub imported_attestations: usize,
    pub skipped_duplicates: usize,
}

/// Parse a `.stet.jsonl` stream into verified [`WireEnvelope`] items, failing closed on any
/// malformed JSON or invalid BIP-340 signature.
pub fn parse_and_verify_jsonl(jsonl: &str) -> Result<Vec<WireEnvelope>, StoreError> {
    let mut envelopes = Vec::new();
    for (idx, raw_line) in jsonl.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let line_no = idx + 1;
        let env: WireEnvelope = serde_json::from_str(line).map_err(|err| {
            StoreError::InvalidInput(format!(
                "invalid WireEnvelope JSON at line {line_no}: {err}"
            ))
        })?;
        if !verify_wire_envelope(&env) {
            return Err(StoreError::InvalidInput(format!(
                "cryptographic signature or digest verification failed for {} `{}` at line {line_no}",
                env.record_kind(),
                env.id()
            )));
        }
        envelopes.push(env);
    }
    Ok(envelopes)
}

/// Collect the deterministic ordered [`WireEnvelope`] sequence for `export_jsonl` and
/// `export_nostr_events`.
///
/// Visibility gate:
/// - `include_staged == false`: only nodes with `effective_visibility == 'public'`
/// - `include_staged == true`: only nodes with `effective_visibility IN ('public', 'staged')`
/// - `vault_only` and `obfuscated` nodes (own or inherited) NEVER cross the wire.
pub(crate) fn collect_export_envelopes(
    conn: &Connection,
    include_staged: bool,
) -> Result<Vec<WireEnvelope>, StoreError> {
    let vis_clause = if include_staged {
        "ev.effective_visibility IN ('public', 'staged')"
    } else {
        "ev.effective_visibility = 'public'"
    };

    let node_sql = format!(
        "SELECT n.id, n.kind, n.author_pubkey, n.author_role, n.parent_id, n.span_start, \
                n.span_end, n.content, n.visibility, n.publish_after, n.meta_json, n.created_at, \
                n.author_sig \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE n.author_sig IS NOT NULL AND {vis_clause} \
         ORDER BY n.created_at ASC, n.id ASC"
    );
    let mut stmt = conn.prepare(&node_sql)?;
    let raw_nodes = stmt
        .query_map([], row_to_node)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let candidate_node_ids: BTreeSet<String> = raw_nodes.iter().map(|n| n.id.clone()).collect();
    // Deterministic topological order on `parent_id`, breaking ties by `(created_at, id)`.
    let mut ordered_nodes = Vec::with_capacity(raw_nodes.len());
    let mut emitted_nodes: BTreeSet<String> = BTreeSet::new();
    let mut remaining_nodes = raw_nodes;
    while !remaining_nodes.is_empty() {
        let mut deferred = Vec::new();
        let mut progressed = false;
        for node in remaining_nodes {
            let parent_ready = match &node.parent_id {
                None => true,
                Some(pid) => !candidate_node_ids.contains(pid) || emitted_nodes.contains(pid),
            };
            if parent_ready {
                emitted_nodes.insert(node.id.clone());
                ordered_nodes.push(WireNode::from_node(&node)?);
                progressed = true;
            } else {
                deferred.push(node);
            }
        }
        if !progressed {
            for node in deferred {
                emitted_nodes.insert(node.id.clone());
                ordered_nodes.push(WireNode::from_node(&node)?);
            }
            break;
        }
        remaining_nodes = deferred;
    }

    // Signed arrows whose endpoints are both in the exported visible set (supporting arrow->arrow
    // chains in topological order).
    let mut arrow_stmt = conn.prepare(
        "SELECT id, source_id, target_id, role, type, votes, weight, canon_hits, ghost_hits, \
                author_pubkey, status, valid_from, valid_until, meta_json, created_at, author_sig \
         FROM arrows \
         WHERE author_sig IS NOT NULL \
         ORDER BY created_at ASC, id ASC",
    )?;
    let all_signed_arrows = arrow_stmt
        .query_map([], row_to_arrow)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut visible_entities: BTreeSet<String> = emitted_nodes.clone();
    let mut ordered_arrows = Vec::new();
    let mut remaining_arrows = all_signed_arrows;
    loop {
        let mut deferred = Vec::new();
        let mut progressed = false;
        for arrow in remaining_arrows {
            if visible_entities.contains(&arrow.source_id)
                && visible_entities.contains(&arrow.target_id)
            {
                visible_entities.insert(arrow.id.clone());
                ordered_arrows.push(WireArrow::from_arrow(&arrow)?);
                progressed = true;
            } else {
                deferred.push(arrow);
            }
        }
        if !progressed {
            break;
        }
        remaining_arrows = deferred;
    }

    // Author pubkeys referenced by exported nodes or arrows -> include matching delegations.
    let mut active_authors: BTreeSet<String> = BTreeSet::new();
    for node in &ordered_nodes {
        active_authors.insert(node.author_pubkey.clone());
    }
    for arrow in &ordered_arrows {
        active_authors.insert(arrow.author_pubkey.clone());
    }

    let all_delegations = load_all_delegations(conn)?;
    let ordered_delegations: Vec<DelegationRecord> = all_delegations
        .into_iter()
        .filter(|d| active_authors.contains(&d.child_pubkey))
        .collect();

    let all_attestations = load_all_attestations(conn)?;
    let ordered_attestations: Vec<AttestationRecord> = all_attestations
        .into_iter()
        .filter(|att| visible_entities.contains(&att.target_id))
        .collect();

    let total = ordered_delegations.len()
        + ordered_nodes.len()
        + ordered_arrows.len()
        + ordered_attestations.len();
    let mut out = Vec::with_capacity(total);
    out.extend(
        ordered_delegations
            .into_iter()
            .map(WireEnvelope::Delegation),
    );
    out.extend(ordered_nodes.into_iter().map(WireEnvelope::Node));
    out.extend(ordered_arrows.into_iter().map(WireEnvelope::Arrow));
    out.extend(
        ordered_attestations
            .into_iter()
            .map(WireEnvelope::Attestation),
    );
    Ok(out)
}

pub(crate) fn export_jsonl_in_conn(
    conn: &Connection,
    include_staged: bool,
) -> Result<ExportBundle, StoreError> {
    let envelopes = collect_export_envelopes(conn, include_staged)?;
    let record_count = envelopes.len();
    let mut jsonl = String::new();
    for env in &envelopes {
        jsonl.push_str(&env.to_jcs_line());
        jsonl.push('\n');
    }
    Ok(ExportBundle {
        jsonl,
        record_count,
    })
}

pub(crate) fn load_all_delegations(conn: &Connection) -> Result<Vec<DelegationRecord>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, operator_pubkey, child_pubkey, author_role, label, created_at, expires_at, sig \
         FROM protocol_delegations ORDER BY created_at ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let role_str: String = row.get(3)?;
        let sig_bytes: Vec<u8> = row.get(7)?;
        Ok(DelegationRecord {
            id: row.get(0)?,
            v: 1,
            record: "delegation".to_owned(),
            operator_pubkey: row.get(1)?,
            child_pubkey: row.get(2)?,
            author_role: AuthorRole::from_stored(&role_str).map_err(to_sql_err)?,
            label: row.get(4)?,
            created_at: row.get(5)?,
            expires_at: row.get(6)?,
            sig: hex::encode(sig_bytes),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) fn load_all_attestations(
    conn: &Connection,
) -> Result<Vec<AttestationRecord>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, target_id, author_pubkey, standing, valid_until, created_at, sig \
         FROM protocol_attestations ORDER BY created_at ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let standing_str: String = row.get(3)?;
        let sig_bytes: Vec<u8> = row.get(6)?;
        Ok(AttestationRecord {
            id: row.get(0)?,
            v: 1,
            record: "attestation".to_owned(),
            target_id: row.get(1)?,
            author_pubkey: row.get(2)?,
            standing: AttestationStanding::from_stored(&standing_str).map_err(to_sql_err)?,
            valid_until: row.get(4)?,
            created_at: row.get(5)?,
            sig: hex::encode(sig_bytes),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn to_sql_err(error: StoreError) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
}

/// Import a peer `.stet.jsonl` stream inside one atomic SQLite transaction under an explicit
/// non-`solo` `slice_id`.
pub(crate) fn import_peer_jsonl_in_tx(
    tx: &Transaction<'_>,
    raw_slice_id: &str,
    jsonl: &str,
) -> Result<ImportReport, StoreError> {
    let slice_id = {
        let trimmed = raw_slice_id.trim();
        if trimmed.is_empty() {
            "peer".to_owned()
        } else {
            trimmed.to_owned()
        }
    };
    if slice_id == "solo" {
        return Err(StoreError::InvalidInput(
            "slice_id `solo` is reserved for the local owner vault".into(),
        ));
    }

    let envelopes = parse_and_verify_jsonl(jsonl)?;
    let mut delegations = Vec::new();
    let mut nodes = Vec::new();
    let mut arrows = Vec::new();
    let mut attestations = Vec::new();

    for env in envelopes {
        match env {
            WireEnvelope::Delegation(d) => delegations.push(d),
            WireEnvelope::Node(n) => nodes.push(n),
            WireEnvelope::Arrow(a) => arrows.push(a),
            WireEnvelope::Attestation(att) => attestations.push(att),
        }
    }

    // Build combined map of known valid delegations (existing DB + incoming stream).
    let mut known_delegations: BTreeMap<String, DelegationRecord> = load_all_delegations(tx)?
        .into_iter()
        .map(|d| (d.child_pubkey.clone(), d))
        .collect();
    for d in &delegations {
        if let Some(existing) = known_delegations.get(&d.child_pubkey) {
            if existing.operator_pubkey != d.operator_pubkey
                || existing.author_role != d.author_role
            {
                return Err(StoreError::InvalidInput(format!(
                    "conflicting delegation for child `{}`",
                    d.child_pubkey
                )));
            }
        }
        known_delegations.insert(d.child_pubkey.clone(), d.clone());
    }

    // Reject any non-human node lacking a root-signed DelegationRecord (or created after expiry).
    for n in &nodes {
        if n.author_role != AuthorRole::Human {
            let Some(del) = known_delegations.get(&n.author_pubkey) else {
                return Err(StoreError::InvalidInput(format!(
                    "non-human node `{}` by `{}` ({}) lacks a signed DelegationRecord",
                    n.id, n.author_pubkey, n.author_role
                )));
            };
            if del.author_role != n.author_role {
                return Err(StoreError::InvalidInput(format!(
                    "node `{}` role `{}` disagrees with delegation role `{}`",
                    n.id, n.author_role, del.author_role
                )));
            }
            if del.expires_at.is_some_and(|exp| n.created_at > exp) {
                return Err(StoreError::InvalidInput(format!(
                    "delegation for `{}` expired before node `{}` was created",
                    n.author_pubkey, n.id
                )));
            }
        } else if known_delegations.contains_key(&n.author_pubkey) {
            return Err(StoreError::InvalidInput(format!(
                "delegated child key `{}` cannot claim human role on node `{}`",
                n.author_pubkey, n.id
            )));
        }
    }

    // Reject any attestation signed by a delegated child key (attestations require a human root).
    for att in &attestations {
        if known_delegations.contains_key(&att.author_pubkey) {
            return Err(StoreError::InvalidInput(format!(
                "attestation `{}` cannot be signed by delegated child key `{}`",
                att.id, att.author_pubkey
            )));
        }
    }

    // Check arrows authored by delegated keys against delegation expiry, and check if an existing
    // local non-human actor lacks a delegation.
    for a in &arrows {
        if let Some(del) = known_delegations.get(&a.author_pubkey) {
            if del.expires_at.is_some_and(|exp| a.created_at > exp) {
                return Err(StoreError::InvalidInput(format!(
                    "delegation for `{}` expired before arrow `{}` was created",
                    a.author_pubkey, a.id
                )));
            }
        } else if let Some((existing_role, _)) = existing_actor_role_origin(tx, &a.author_pubkey)? {
            if existing_role != AuthorRole::Human {
                return Err(StoreError::InvalidInput(format!(
                    "arrow `{}` by non-human `{}` lacks a signed DelegationRecord",
                    a.id, a.author_pubkey
                )));
            }
        }
    }

    let now = now_ms();
    let mut report = ImportReport {
        slice_id: slice_id.clone(),
        imported_nodes: 0,
        imported_arrows: 0,
        imported_delegations: 0,
        imported_attestations: 0,
        skipped_duplicates: 0,
    };

    // 1. Persist delegations and their root + child actors.
    for d in &delegations {
        ensure_peer_root_actor(tx, &d.operator_pubkey, d.created_at)?;
        ensure_peer_delegated_actor(tx, d)?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM protocol_delegations WHERE id = ?1",
                params![d.id],
                |row| row.get(0),
            )
            .optional()?;
        if existing.is_some() {
            report.skipped_duplicates += 1;
        } else {
            let sig_bytes = hex::decode(&d.sig)
                .map_err(|_| StoreError::InvalidInput("invalid delegation sig hex".into()))?;
            tx.execute(
                "INSERT INTO protocol_delegations(id, operator_pubkey, child_pubkey, author_role, \
                                                  label, created_at, expires_at, sig) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    d.id,
                    d.operator_pubkey,
                    d.child_pubkey,
                    d.author_role.as_str(),
                    d.label,
                    d.created_at,
                    d.expires_at,
                    sig_bytes
                ],
            )?;
            report.imported_delegations += 1;
        }
    }

    // 2. Topologically order incoming nodes on `parent_id` and insert with `visibility = Public`.
    let batch_node_ids: BTreeSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let mut pending_nodes = nodes;
    let mut inserted_node_ids: BTreeSet<String> = BTreeSet::new();
    while !pending_nodes.is_empty() {
        let mut deferred = Vec::new();
        let mut progressed = false;
        for n in pending_nodes {
            let parent_waiting = n.parent_id.as_ref().is_some_and(|pid| {
                batch_node_ids.contains(pid) && !inserted_node_ids.contains(pid)
            });
            if parent_waiting {
                deferred.push(n);
                continue;
            }
            import_one_node(tx, &slice_id, &n, &known_delegations, now, &mut report)?;
            inserted_node_ids.insert(n.id);
            progressed = true;
        }
        if !progressed {
            return Err(StoreError::InvalidInput(
                "cyclic or unresolvable parent_id chain in imported peer nodes".into(),
            ));
        }
        pending_nodes = deferred;
    }

    // 3. Topologically order incoming arrows (in case of arrow->arrow links) and insert as
    //    `Proposed` until attested by a valid root `AttestationRecord`.
    let batch_arrow_ids: BTreeSet<String> = arrows.iter().map(|a| a.id.clone()).collect();
    let mut pending_arrows = arrows;
    let mut inserted_arrow_ids: BTreeSet<String> = BTreeSet::new();
    while !pending_arrows.is_empty() {
        let mut deferred = Vec::new();
        let mut progressed = false;
        for a in pending_arrows {
            let waiting_src = batch_arrow_ids.contains(&a.source_id)
                && !inserted_arrow_ids.contains(&a.source_id);
            let waiting_dst = batch_arrow_ids.contains(&a.target_id)
                && !inserted_arrow_ids.contains(&a.target_id);
            if waiting_src || waiting_dst {
                deferred.push(a);
                continue;
            }
            import_one_arrow(tx, &slice_id, &a, &known_delegations, now, &mut report)?;
            inserted_arrow_ids.insert(a.id);
            progressed = true;
        }
        if !progressed {
            return Err(StoreError::InvalidInput(
                "cyclic arrow-to-arrow dependency in imported peer arrows".into(),
            ));
        }
        pending_arrows = deferred;
    }

    // 4. Verify authorization and materialize incoming root `AttestationRecord`s.
    let mut sorted_attestations = attestations;
    sorted_attestations.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    for att in &sorted_attestations {
        import_one_attestation(tx, att, &mut report)?;
    }

    Ok(report)
}

fn existing_actor_role_origin(
    conn: &Connection,
    pubkey: &str,
) -> Result<Option<(AuthorRole, String)>, StoreError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT author_role, key_origin FROM actors WHERE pubkey = ?1",
            params![pubkey],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match row {
        Some((role_str, origin)) => Ok(Some((AuthorRole::from_stored(&role_str)?, origin))),
        None => Ok(None),
    }
}

fn ensure_peer_root_actor(
    tx: &Transaction<'_>,
    pubkey: &str,
    created_at: i64,
) -> Result<(), StoreError> {
    if let Some((role, _origin)) = existing_actor_role_origin(tx, pubkey)? {
        if role != AuthorRole::Human {
            return Err(StoreError::InvalidInput(format!(
                "actor `{pubkey}` is stored as `{role}`, cannot act as human root"
            )));
        }
        return Ok(());
    }
    tx.execute(
        "INSERT INTO actors(pubkey, author_role, key_origin, operator_key, display_name, \
                            cohort_tags, created_at) \
         VALUES (?1, 'human', 'root_secp256k1', NULL, 'peer', '[\"peer\"]', ?2)",
        params![pubkey, created_at],
    )?;
    Ok(())
}

fn ensure_peer_delegated_actor(
    tx: &Transaction<'_>,
    del: &DelegationRecord,
) -> Result<(), StoreError> {
    let existing: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT author_role, operator_key FROM actors WHERE pubkey = ?1",
            params![del.child_pubkey],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((role_str, op_key)) = existing {
        let role = AuthorRole::from_stored(&role_str)?;
        if role != del.author_role || op_key.as_deref() != Some(del.operator_pubkey.as_str()) {
            return Err(StoreError::InvalidInput(format!(
                "delegated actor `{}` conflicts with existing actor record",
                del.child_pubkey
            )));
        }
        return Ok(());
    }
    tx.execute(
        "INSERT INTO actors(pubkey, author_role, key_origin, operator_key, display_name, \
                            cohort_tags, created_at) \
         VALUES (?1, ?2, 'derived_child', ?3, ?4, '[\"peer\"]', ?5)",
        params![
            del.child_pubkey,
            del.author_role.as_str(),
            del.operator_pubkey,
            del.label,
            del.created_at
        ],
    )?;
    Ok(())
}

fn reject_if_vault_only(tx: &Transaction<'_>, target_id: &str) -> Result<(), StoreError> {
    let hidden: Option<String> = tx
        .query_row(
            "SELECT effective_visibility FROM node_effective_visibility \
             WHERE node_id = ?1 AND effective_visibility = 'vault_only'",
            params![target_id],
            |row| row.get(0),
        )
        .optional()?;
    if hidden.is_some() {
        return Err(StoreError::InvalidInput(format!(
            "peer record cannot reference unknown or private id `{target_id}`"
        )));
    }
    Ok(())
}

fn record_peer_slice(
    tx: &Transaction<'_>,
    slice_id: &str,
    record_kind: &str,
    record_id: &str,
    now: i64,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT OR IGNORE INTO protocol_peer_slices(slice_id, record_kind, record_id, imported_at) \
         VALUES (?1, ?2, ?3, ?4)",
        params![slice_id, record_kind, record_id, now],
    )?;
    Ok(())
}

fn import_one_node(
    tx: &Transaction<'_>,
    slice_id: &str,
    node: &WireNode,
    known_delegations: &BTreeMap<String, DelegationRecord>,
    now: i64,
    report: &mut ImportReport,
) -> Result<(), StoreError> {
    if node.author_role == AuthorRole::Human {
        ensure_peer_root_actor(tx, &node.author_pubkey, node.created_at)?;
    } else if let Some(del) = known_delegations.get(&node.author_pubkey) {
        ensure_peer_root_actor(tx, &del.operator_pubkey, del.created_at)?;
        ensure_peer_delegated_actor(tx, del)?;
    }

    if let Some(existing_sig) = tx
        .query_row(
            "SELECT author_sig FROM nodes WHERE id = ?1",
            params![node.id],
            |row| row.get::<_, Option<Vec<u8>>>(0),
        )
        .optional()?
    {
        let existing_hex = existing_sig.map(hex::encode);
        if existing_hex.as_deref() != Some(node.sig.as_str()) {
            return Err(StoreError::InvalidInput(format!(
                "imported node `{}` conflicts with an existing node of the same id",
                node.id
            )));
        }
        record_peer_slice(tx, slice_id, "node", &node.id, now)?;
        report.skipped_duplicates += 1;
        return Ok(());
    }

    if let Some(parent_id) = &node.parent_id {
        reject_if_vault_only(tx, parent_id)?;
        let parent_exists: Option<String> = tx
            .query_row(
                "SELECT id FROM nodes WHERE id = ?1",
                params![parent_id],
                |row| row.get(0),
            )
            .optional()?;
        if parent_exists.is_none() {
            return Err(StoreError::InvalidInput(format!(
                "imported node `{}` references missing parent_id `{parent_id}`",
                node.id
            )));
        }
    }

    let sig_bytes = hex::decode(&node.sig)
        .map_err(|_| StoreError::InvalidInput("invalid node sig hex".into()))?;
    let meta_json = jcs_string(&node.meta);
    tx.execute(
        "INSERT INTO nodes(id, kind, author_pubkey, author_role, parent_id, span_start, span_end, \
                           content, visibility, publish_after, meta_json, created_at, author_sig) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'public', NULL, ?9, ?10, ?11)",
        params![
            node.id,
            node.kind.as_str(),
            node.author_pubkey,
            node.author_role.as_str(),
            node.parent_id,
            node.span.map(|s| s.0),
            node.span.map(|s| s.1),
            node.content,
            meta_json,
            node.created_at,
            sig_bytes
        ],
    )?;
    tx.execute(
        "INSERT INTO nodes_fts(id, content) VALUES (?1, ?2)",
        params![node.id, node.content],
    )?;
    record_peer_slice(tx, slice_id, "node", &node.id, now)?;
    report.imported_nodes += 1;
    Ok(())
}

fn import_one_arrow(
    tx: &Transaction<'_>,
    slice_id: &str,
    arrow: &WireArrow,
    known_delegations: &BTreeMap<String, DelegationRecord>,
    now: i64,
    report: &mut ImportReport,
) -> Result<(), StoreError> {
    if let Some(del) = known_delegations.get(&arrow.author_pubkey) {
        ensure_peer_root_actor(tx, &del.operator_pubkey, del.created_at)?;
        ensure_peer_delegated_actor(tx, del)?;
    } else {
        ensure_peer_root_actor(tx, &arrow.author_pubkey, arrow.created_at)?;
    }

    if let Some(existing_sig) = tx
        .query_row(
            "SELECT author_sig FROM arrows WHERE id = ?1",
            params![arrow.id],
            |row| row.get::<_, Option<Vec<u8>>>(0),
        )
        .optional()?
    {
        let existing_hex = existing_sig.map(hex::encode);
        if existing_hex.as_deref() != Some(arrow.sig.as_str()) {
            return Err(StoreError::InvalidInput(format!(
                "imported arrow `{}` conflicts with an existing arrow of the same id",
                arrow.id
            )));
        }
        record_peer_slice(tx, slice_id, "arrow", &arrow.id, now)?;
        report.skipped_duplicates += 1;
        return Ok(());
    }

    for endpoint in [&arrow.source_id, &arrow.target_id] {
        reject_if_vault_only(tx, endpoint)?;
        let node_exists: Option<String> = tx
            .query_row(
                "SELECT id FROM nodes WHERE id = ?1",
                params![endpoint],
                |row| row.get(0),
            )
            .optional()?;
        let arrow_exists: Option<String> = tx
            .query_row(
                "SELECT id FROM arrows WHERE id = ?1",
                params![endpoint],
                |row| row.get(0),
            )
            .optional()?;
        if node_exists.is_none() && arrow_exists.is_none() {
            return Err(StoreError::InvalidInput(format!(
                "imported arrow `{}` references unknown endpoint `{endpoint}`",
                arrow.id
            )));
        }
    }

    if matches!(
        arrow.role,
        ArrowRole::Causal | ArrowRole::Structural | ArrowRole::Compilation
    ) && arrow_would_cycle(tx, &arrow.source_id, &arrow.target_id)?
    {
        return Err(StoreError::EdgeConflict(format!(
            "imported arrow {} -> {} would create a cycle in acyclic Arrow roles",
            arrow.source_id, arrow.target_id
        )));
    }

    let sig_bytes = hex::decode(&arrow.sig)
        .map_err(|_| StoreError::InvalidInput("invalid arrow sig hex".into()))?;
    let meta_json = jcs_string(&arrow.meta);
    // Remote peer arrows land as `proposed` until accompanied by a verified root `Attestation`.
    tx.execute(
        "INSERT INTO arrows(id, source_id, target_id, role, type, weight, author_pubkey, status, \
                            valid_from, valid_until, meta_json, created_at, author_sig) \
         VALUES (?1, ?2, ?3, ?4, ?5, 1.0, ?6, 'proposed', ?7, NULL, ?8, ?9, ?10)",
        params![
            arrow.id,
            arrow.source_id,
            arrow.target_id,
            arrow.role.as_str(),
            arrow.arrow_type.as_str(),
            arrow.author_pubkey,
            arrow.valid_from,
            meta_json,
            arrow.created_at,
            sig_bytes
        ],
    )?;
    record_peer_slice(tx, slice_id, "arrow", &arrow.id, now)?;
    report.imported_arrows += 1;
    Ok(())
}

fn author_or_operator_root(conn: &Connection, author_pubkey: &str) -> Result<String, StoreError> {
    let op: Option<Option<String>> = conn
        .query_row(
            "SELECT operator_key FROM actors WHERE pubkey = ?1",
            params![author_pubkey],
            |row| row.get(0),
        )
        .optional()?;
    match op {
        Some(Some(operator)) => Ok(operator),
        Some(None) => Ok(author_pubkey.to_owned()),
        None => Err(StoreError::ActorNotFound(author_pubkey.to_owned())),
    }
}

fn import_one_attestation(
    tx: &Transaction<'_>,
    att: &AttestationRecord,
    report: &mut ImportReport,
) -> Result<(), StoreError> {
    ensure_peer_root_actor(tx, &att.author_pubkey, att.created_at)?;
    reject_if_vault_only(tx, &att.target_id)?;

    if let Some(arrow) = arrow_in_tx(tx, &att.target_id)? {
        let authorized_root = author_or_operator_root(tx, &arrow.author_pubkey)?;
        if att.author_pubkey != authorized_root {
            return Err(StoreError::InvalidInput(format!(
                "attestation `{}` by `{}` is not authorized for arrow `{}` (root `{authorized_root}`)",
                att.id, att.author_pubkey, arrow.id
            )));
        }
        if let Some(until) = att.valid_until {
            if until <= arrow.valid_from {
                return Err(StoreError::InvalidInput(
                    "attestation valid_until must be > arrow.valid_from".into(),
                ));
            }
        }
        let already: Option<String> = tx
            .query_row(
                "SELECT id FROM protocol_attestations WHERE id = ?1",
                params![att.id],
                |row| row.get(0),
            )
            .optional()?;
        if already.is_some() {
            report.skipped_duplicates += 1;
            return Ok(());
        }
        insert_attestation_row(tx, att)?;
        materialize_arrow_attestation(tx, &arrow, att.standing, att.valid_until)?;
        report.imported_attestations += 1;
        return Ok(());
    }

    let node_author: Option<String> = tx
        .query_row(
            "SELECT author_pubkey FROM nodes WHERE id = ?1",
            params![att.target_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(node_author) = node_author else {
        return Err(StoreError::InvalidInput(format!(
            "attestation `{}` targets unknown record `{}`",
            att.id, att.target_id
        )));
    };
    let authorized_root = author_or_operator_root(tx, &node_author)?;
    if att.author_pubkey != authorized_root {
        return Err(StoreError::InvalidInput(format!(
            "attestation `{}` by `{}` is not authorized for node `{}`",
            att.id, att.author_pubkey, att.target_id
        )));
    }
    let already: Option<String> = tx
        .query_row(
            "SELECT id FROM protocol_attestations WHERE id = ?1",
            params![att.id],
            |row| row.get(0),
        )
        .optional()?;
    if already.is_some() {
        report.skipped_duplicates += 1;
        return Ok(());
    }
    insert_attestation_row(tx, att)?;
    materialize_node_attestation(tx, &att.target_id, att.standing)?;
    report.imported_attestations += 1;
    Ok(())
}

pub(crate) fn insert_attestation_row(
    tx: &Transaction<'_>,
    att: &AttestationRecord,
) -> Result<(), StoreError> {
    let sig_bytes = hex::decode(&att.sig)
        .map_err(|_| StoreError::InvalidInput("invalid attestation sig hex".into()))?;
    tx.execute(
        "INSERT OR IGNORE INTO protocol_attestations(id, target_id, author_pubkey, standing, \
                                                     valid_until, created_at, sig) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            att.id,
            att.target_id,
            att.author_pubkey,
            att.standing.as_str(),
            att.valid_until,
            att.created_at,
            sig_bytes
        ],
    )?;
    Ok(())
}

pub(crate) fn materialize_arrow_attestation(
    tx: &Transaction<'_>,
    arrow: &crate::v8::model::Arrow,
    standing: AttestationStanding,
    valid_until: Option<i64>,
) -> Result<(), StoreError> {
    if let Some(until) = valid_until {
        if until <= arrow.valid_from {
            return Err(StoreError::InvalidInput(
                "valid_until must be > arrow.valid_from".into(),
            ));
        }
    }
    match standing {
        AttestationStanding::Canon => {
            if arrow.status == ArrowStatus::Pruned
                && matches!(
                    arrow.role,
                    ArrowRole::Causal | ArrowRole::Structural | ArrowRole::Compilation
                )
                && arrow_would_cycle(tx, &arrow.source_id, &arrow.target_id)?
            {
                return Err(StoreError::EdgeConflict(format!(
                    "re-canonizing arrow {} -> {} would create a cycle",
                    arrow.source_id, arrow.target_id
                )));
            }
            let new_weight = if arrow.weight < 1.0 {
                1.0
            } else {
                arrow.weight
            };
            let next_until = valid_until.or(arrow.valid_until);
            tx.execute(
                "UPDATE arrows SET status = 'canon', weight = ?1, valid_until = ?2 WHERE id = ?3",
                params![new_weight, next_until, arrow.id],
            )?;
            if arrow.arrow_type == ArrowType::Supersedes {
                tx.execute(
                    "UPDATE arrows SET valid_until = ?1 \
                     WHERE source_id = ?2 AND id <> ?3 AND status <> 'pruned' \
                       AND valid_from < ?1 AND (valid_until IS NULL OR valid_until > ?1)",
                    params![arrow.valid_from, arrow.target_id, arrow.id],
                )?;
            }
        }
        AttestationStanding::Pruned | AttestationStanding::Revoked => {
            let next_until = valid_until.or(arrow.valid_until);
            tx.execute(
                "UPDATE arrows SET status = 'pruned', weight = -1.0, valid_until = ?1 WHERE id = ?2",
                params![next_until, arrow.id],
            )?;
        }
    }
    Ok(())
}

pub(crate) fn materialize_node_attestation(
    tx: &Transaction<'_>,
    node_id: &str,
    standing: AttestationStanding,
) -> Result<(), StoreError> {
    match standing {
        AttestationStanding::Pruned | AttestationStanding::Revoked => {
            crate::v8::update_node_ui_state_in_tx(tx, node_id, "pruned")?;
        }
        AttestationStanding::Canon => {
            crate::v8::update_node_ui_state_in_tx(tx, node_id, "canon")?;
        }
    }
    Ok(())
}
