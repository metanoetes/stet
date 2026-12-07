//! The vault: one encrypted database, one writer thread, one identity, and the operations the webview needs.
//!
//! This is the headless persistence core. `commands/` wraps it in `#[tauri::command]`s and nothing else, so everything
//! an ack or a burst query means can be proven headlessly (`tests/relaunch.rs`, `workers::l2`).
//!
//! - Writes go through the S1 `WriteQueue`: the returned receiver resolves with a `DurableAck` only after the
//!   transaction COMMITTED under `synchronous=FULL`. There is no other way to obtain one (`DurableAck`'s field is
//!   private to `queue.rs`).
//! - Reads (`load_doc`, `l2_bursts`, and the Layer 2 worker's `l1_events` reader) use separate `query_only`
//!   connections, so reads never queue behind (or block) the writer.
//! - The `Key` is injected. This module never reads a keychain; `commands/` builds the key (guardrail G2).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use super::ghost::{self, LineageForNodeOut, LineageMilestoneOut, ParagraphMarkOut};
use super::model_configs::{self, ModelConfigRecord};
use super::taste::{self as taste_store, TasteProfileOut};
use crate::core::taste::{self, DocScope, NewRule, ResetTarget, Scope as TasteScope, StatePlan, TraitState};
use super::wire::{self, BurstDto, ChangeMetaIn, EventsBatchIn, ModelConfigIn, NewProposalIn, ResolveProposalIn, ValidBatch, WireError};
use super::{batch, bursts, changes, open, open_reader, policy, proposals, text, DurableAck, Key, PostCommitHook, StoreError, WriteHandle, WriteQueue};
use crate::core::burst::{structural_reason, BurstConfig, EventKind, L1Event, OpType};
use crate::core::doc_id_from_bytes;
use crate::core::identity::{ensure_identity, export_mnemonic, Identity, IdentityError};
use crate::keychain::KeyStore;
use crate::workers::l2::{self, ClockFn, L2Worker};

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Identity(#[from] IdentityError),
}

/// What `load_doc` returns: the latest snapshot (none until compaction exists) and the changes after it, in ingest
/// order. Replaying them into an empty Automerge doc reproduces the document.
#[derive(Debug, PartialEq, Eq)]
pub struct LoadedDoc {
    pub snapshot: Option<Vec<u8>>,
    pub changes: Vec<Vec<u8>>,
}

pub type AckRx = oneshot::Receiver<Result<DurableAck, StoreError>>;

/// What a background worker needs to read and write this vault without owning it: where the database is, a copy of
/// the (zeroize-on-drop) key for its own `query_only` readers, and a handle onto the single writer. It names no
/// network type, so `store/` stays free of `crate::net`; the Layer 3 worker brings its own transport.
pub struct StoreAccess {
    pub path: PathBuf,
    pub key: Key,
    pub writer: WriteHandle,
}

pub struct Vault {
    queue: WriteQueue,
    path: PathBuf,
    key: Key,
    identity: Identity,
    default_doc_id: String,
    l2_config: BurstConfig,
    l2_wake: Mutex<Option<PostCommitHook>>,
}

impl Vault {
    /// Open (creating if absent) the database at `path` with `key`, make sure the identity exists, and start the writer.
    ///
    /// `fresh_doc` is 16 random bytes the CALLER supplies (this crate's `core` takes no rng): used only when the
    /// database has no document yet, and not stored until that document's first change is appended.
    pub fn open(path: &Path, key: Key, ks: &dyn KeyStore, now_ms: i64, fresh_doc: [u8; 16]) -> Result<Vault, VaultError> {
        Self::open_with_l2_config(path, key, ks, now_ms, fresh_doc, BurstConfig::default())
    }

    pub fn open_with_l2_config(
        path: &Path,
        key: Key,
        ks: &dyn KeyStore,
        now_ms: i64,
        fresh_doc: [u8; 16],
        l2_config: BurstConfig,
    ) -> Result<Vault, VaultError> {
        let mut conn = open(path, &key)?;
        // Writes the seed rows on first run, so it must precede the writer thread (S2 note).
        let identity = ensure_identity(&mut conn, ks, now_ms)?;
        let default_doc_id = latest_doc(&conn)?.unwrap_or_else(|| doc_id_from_bytes(fresh_doc));
        Ok(Vault {
            queue: WriteQueue::spawn(conn),
            path: path.to_path_buf(),
            key,
            identity,
            default_doc_id,
            l2_config,
            l2_wake: Mutex::new(None),
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn default_doc_id(&self) -> &str {
        &self.default_doc_id
    }

    pub fn l2_config(&self) -> &BurstConfig {
        &self.l2_config
    }

    /// Spawn the background Layer 2 worker thread over a `query_only` reader and wire its wake hook so any
    /// structural event committed through `append_events` triggers an immediate pass after `COMMIT`.
    pub fn spawn_l2_worker(&self, tick_interval: Duration, clock: ClockFn) -> Result<L2Worker, StoreError> {
        let writer = self.queue.handle()?;
        let worker = L2Worker::spawn(
            self.path.clone(),
            self.key.duplicate(),
            writer,
            self.l2_config.clone(),
            tick_interval,
            clock,
        );
        *self.l2_wake.lock().unwrap() = Some(worker.wake_hook());
        Ok(worker)
    }

    /// Everything a background worker (Layer 3) needs to open readers and enqueue writes. Starts nothing.
    /// This vault's agent identity — the NIP-06 child key a card is written under. Never the human's: a card that read
    /// under the author's key could be mistaken for the author.
    pub fn agent_pubkey(&self) -> [u8; 32] {
        self.identity.agent_pubkey
    }

    pub fn store_access(&self) -> Result<StoreAccess, StoreError> {
        Ok(StoreAccess { path: self.path.clone(), key: self.key.duplicate(), writer: self.queue.handle()? })
    }

    /// Run one synchronous, deterministic Layer 2 pass at `now_ms` (reads via `open_reader`, writes closed bursts only).
    pub fn run_l2_pass(&self, now_ms: i64) -> Result<usize, StoreError> {
        let writer = self.queue.handle()?;
        l2::run_pass(&self.path, &self.key, &writer, &self.l2_config, now_ms)
    }

    /// Queue one Automerge change. Idempotent on its hash. The receiver resolves only after COMMIT.
    pub fn append_change(&self, meta: ChangeMetaIn, bytes: Vec<u8>) -> Result<AckRx, WireError> {
        let (change, heads, texts) = meta.into_parts(bytes)?;
        Ok(self.queue.enqueue(Box::new(move |tx| {
            changes::ensure_doc(tx, &change.doc_id, change.ingested_ms)?;
            changes::append(tx, &change)?;
            // The projection rides the same transaction as the change it describes (D1). A reader therefore cannot see a
            // change without the text that change produced — no window in which a card could be built on old prose.
            text::upsert_projection(tx, &change.doc_id, &heads, &texts, change.ingested_ms)?;
            Ok(())
        })))
    }

    /// Queue one change's derived Layer 1 rows and node births/ends, atomically.
    /// If the batch carries a structural boundary (`enter`, `paste`, `big_delete`, `ai_resolution`), the L2 worker
    /// (when running) is woken immediately after `COMMIT`.
    pub fn append_events(&self, batch_in: EventsBatchIn) -> Result<AckRx, WireError> {
        let b = batch_in.validate()?;
        let post_commit = if batch_has_structural_event(&b, &self.l2_config) {
            self.l2_wake.lock().unwrap().clone()
        } else {
            None
        };
        Ok(self.queue.enqueue_with_post_commit(Box::new(move |tx| batch::append_batch(tx, &b)), post_commit))
    }

    /// Everything stored for `doc_id`, read through a separate read-only connection.
    pub fn load_doc(&self, doc_id: &str) -> Result<LoadedDoc, StoreError> {
        let conn = open_reader(&self.path, &self.key)?;
        let snap: Option<(i64, Vec<u8>)> = conn
            .query_row(
                "SELECT covers_ord, bytes FROM am_snapshots WHERE doc_id = ?1 ORDER BY covers_ord DESC LIMIT 1",
                [doc_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let after = snap.as_ref().map_or(0, |s| s.0);
        let changes = changes::load_since(&conn, doc_id, after)?.into_iter().map(|c| c.bytes).collect();
        Ok(LoadedDoc { snapshot: snap.map(|s| s.1), changes })
    }

    /// Persisted Layer 2 bursts for `doc_id` overlapping `[from_tx, to_tx]`, read through a `query_only` connection.
    pub fn l2_bursts(
        &self,
        doc_id: &str,
        from_tx: Option<i64>,
        to_tx: Option<i64>,
    ) -> Result<Vec<BurstDto>, StoreError> {
        let conn = open_reader(&self.path, &self.key)?;
        let rows = bursts::query_bursts(&conn, doc_id, from_tx, to_tx)?;
        Ok(rows.into_iter().map(BurstDto::from).collect())
    }

    // ---- Ghost View (Phase 3 slice C): reads only, each on its own `query_only` connection --------------------------

    /// One paragraph's story: its lineage rows and those of every paragraph in its walk, plus what became of each.
    pub fn lineage_for_node(&self, doc_id: &str, node_id: &str) -> Result<LineageForNodeOut, StoreError> {
        let conn = open_reader(&self.path, &self.key)?;
        ghost::lineage_for_node(&conn, doc_id, node_id)
    }

    /// The timeline's milestones for `doc_id`, `tx_first` order, without any lineage text.
    pub fn lineage_index(&self, doc_id: &str) -> Result<Vec<LineageMilestoneOut>, StoreError> {
        let conn = open_reader(&self.path, &self.key)?;
        ghost::lineage_index(&conn, doc_id)
    }

    /// Per paragraph with lineage: its row count and latest classification (the gutter's marks).
    pub fn lineage_paragraph_map(&self, doc_id: &str) -> Result<Vec<ParagraphMarkOut>, StoreError> {
        let conn = open_reader(&self.path, &self.key)?;
        ghost::paragraph_map(&conn, doc_id)
    }

    /// Both model slots (`background`, then `agent`), read through a `query_only` connection. Phase 3: no key is
    /// read here; the command layer asks the keychain for `key_present`.
    pub fn model_configs(&self) -> Result<Vec<ModelConfigRecord>, StoreError> {
        let conn = open_reader(&self.path, &self.key)?;
        model_configs::load_all(&conn)
    }

    /// Queue an upsert of one model slot after validating it at the boundary. The receiver resolves only after
    /// COMMIT, like every other write.
    pub fn set_model_config(&self, cfg: ModelConfigIn) -> Result<AckRx, WireError> {
        let rec = cfg.into_record()?;
        Ok(self.queue.enqueue(Box::new(move |tx| model_configs::upsert(tx, &rec))))
    }

    // ---- the taste profile (Phase 3 slice B2) ----------------------------------------------------------------------
    //
    // Every write here is decided twice: once on a reader (so an idempotent call, or a refused one, never costs a
    // commit and is answered honestly) and again inside the writer's transaction (so a race cannot slip a pin past
    // the cap). `None` from a method below means "nothing to write", and nothing was queued. No method deletes.

    /// The panel's whole answer for `doc_id`, one read snapshot.
    pub fn taste_profile(&self, doc_id: &str, now_ms: i64) -> Result<TasteProfileOut, StoreError> {
        let conn = open_reader(&self.path, &self.key)?;
        taste_store::build_profile(&conn, doc_id, now_ms)
    }

    /// Pin / unpin / mute / unmute (`target` is the state the trait should end in; `Active` undoes a pin or a mute).
    pub fn taste_set_trait_state(
        &self,
        doc_id: &str,
        trait_id: i64,
        target: TraitState,
        now_ms: i64,
    ) -> Result<Option<AckRx>, StoreError> {
        fn plan(conn: &Connection, doc_id: &str, trait_id: i64, target: TraitState, now_ms: i64) -> Result<Option<StatePlan>, StoreError> {
            let settings = taste_store::load_settings(conn, doc_id)?;
            let mut traits = taste_store::load_traits(conn, doc_id)?;
            if !traits.iter().any(|t| t.trait_id == trait_id) {
                traits.extend(taste_store::load_trait(conn, trait_id)?);
            }
            Ok(taste::set_state(&settings, &traits, trait_id, target, now_ms)?)
        }
        let reader = open_reader(&self.path, &self.key)?;
        if plan(&reader, doc_id, trait_id, target, now_ms)?.is_none() {
            return Ok(None);
        }
        drop(reader);
        let doc_id = doc_id.to_owned();
        Ok(Some(self.queue.enqueue(Box::new(move |tx| match plan(tx, &doc_id, trait_id, target, now_ms)? {
            Some(p) => taste_store::apply_state(tx, &p),
            None => Ok(()),
        }))))
    }

    /// Add an Author Rule. Refused up front (empty / over-long text, a full cap), never queued half-checked.
    pub fn taste_add_rule(
        &self,
        doc_id: &str,
        scope: TasteScope,
        text: &str,
        priority: i64,
        now_ms: i64,
    ) -> Result<AckRx, StoreError> {
        fn shape(conn: &Connection, doc_id: &str, scope: TasteScope, text: &str, priority: i64, now_ms: i64) -> Result<NewRule, StoreError> {
            let settings = taste_store::load_settings(conn, doc_id)?;
            let rules = taste_store::load_rules(conn, doc_id)?;
            Ok(taste::add_rule(&settings, &rules, scope, text, priority, now_ms)?)
        }
        let reader = open_reader(&self.path, &self.key)?;
        shape(&reader, doc_id, scope, text, priority, now_ms)?;
        drop(reader);
        let (doc_id, text) = (doc_id.to_owned(), text.to_owned());
        Ok(self.queue.enqueue(Box::new(move |tx| {
            let rule = shape(tx, &doc_id, scope, &text, priority, now_ms)?;
            // A document-scoped rule's foreign key needs the document row; a rule can be written before a keystroke.
            if let Some(d) = &rule.doc_id {
                changes::ensure_doc(tx, d, now_ms)?;
            }
            taste_store::insert_rule(tx, &rule).map(|_| ())
        })))
    }

    /// Soft-retire a rule (`retired_ms`; the row stays). `None` when it was already retired.
    pub fn taste_retire_rule(&self, rule_id: i64, now_ms: i64) -> Result<Option<AckRx>, StoreError> {
        let reader = open_reader(&self.path, &self.key)?;
        let rule = taste_store::load_rule(&reader, rule_id)?.ok_or(taste::TasteError::RuleNotFound(rule_id))?;
        if taste::retire_rule(&rule, now_ms).is_none() {
            return Ok(None);
        }
        drop(reader);
        Ok(Some(self.queue.enqueue(Box::new(move |tx| {
            taste_store::apply_retire(tx, &taste::RetirePlan { rule_id, retired_ms: now_ms })
        }))))
    }

    /// Reset the profile: write a watermark. Never a delete. `Global` resets the global traits everywhere;
    /// `Document` resets that document's traits only.
    pub fn taste_reset(&self, target: ResetTarget, now_ms: i64) -> Result<AckRx, StoreError> {
        let plan = taste::reset_watermark(target, now_ms);
        Ok(self.queue.enqueue(Box::new(move |tx| taste_store::apply_reset(tx, &plan, now_ms))))
    }

    /// `docs.taste_scope`. `None` when the document already has that scope (nothing is written).
    pub fn doc_set_taste_scope(&self, doc_id: &str, scope: DocScope, now_ms: i64) -> Result<Option<AckRx>, StoreError> {
        let reader = open_reader(&self.path, &self.key)?;
        if taste_store::load_settings(&reader, doc_id)?.doc_scope == scope {
            return Ok(None);
        }
        drop(reader);
        let doc_id = doc_id.to_owned();
        Ok(Some(self.queue.enqueue(Box::new(move |tx| taste_store::set_doc_scope(tx, &doc_id, scope, now_ms)))))
    }

    /// `docs.vault_only` (0007). `None` when the flag already is what the caller asked for: nothing is written, so
    /// there is no commit to wait for and the badge has nothing to say.
    pub fn doc_set_vault_only(&self, doc_id: &str, vault_only: bool, now_ms: i64) -> Result<Option<AckRx>, StoreError> {
        let reader = open_reader(&self.path, &self.key)?;
        if policy::vault_only(&reader, doc_id)? == vault_only {
            return Ok(None);
        }
        drop(reader);
        let doc_id = doc_id.to_owned();
        Ok(Some(self.queue.enqueue(Box::new(move |tx| {
            policy::set_vault_only(tx, &doc_id, vault_only, now_ms).map(|_| ())
        }))))
    }

    /// The gate every outbound lane asks before it spends a model call. Read-only, no key in the answer.
    pub fn doc_is_vault_only(&self, doc_id: &str) -> Result<bool, StoreError> {
        let reader = open_reader(&self.path, &self.key)?;
        policy::vault_only(&reader, doc_id)
    }

    /// The same gate for a call that names a proposal rather than a document (`proposal_recompute`). An unknown
    /// proposal is `false` here: the worker refuses it with a better message than "vault-only".
    pub fn proposal_is_vault_only(&self, proposal_id: &str) -> Result<bool, StoreError> {
        let reader = open_reader(&self.path, &self.key)?;
        match proposals::doc_id_of(&reader, proposal_id)? {
            Some(doc) => policy::vault_only(&reader, &doc),
            None => Ok(false),
        }
    }

    // ---- the margin (Phase 4 slice A) -----------------------------------------------------------------------------
    //
    // Proposals and threads are private rows, never in the CRDT. Nothing here writes the document: `append_change`
    // is the only door for that, and the webview alone walks through it. Every write is one queued transaction, so a
    // refusal inside `proposals::resolve` rolls the whole resolution back and the proposal stays pending.

    /// Every proposal of `doc_id`, oldest first (resolved and stale ones included: history). Staleness is the caller's
    /// to compute against the live document (`store::proposals::state_of`); it is never stored.
    pub fn proposals(&self, doc_id: &str) -> Result<Vec<proposals::ProposalOut>, StoreError> {
        let conn = open_reader(&self.path, &self.key)?;
        proposals::list(&conn, doc_id)
    }

    pub fn threads(&self, doc_id: &str) -> Result<Vec<proposals::ThreadOut>, StoreError> {
        let conn = open_reader(&self.path, &self.key)?;
        proposals::threads_list(&conn, doc_id)
    }

    /// Store a proposal the caller already has text for (4B's tool call ends here). `agent_pubkey` is this vault's
    /// agent identity; the caller cannot name another.
    pub fn proposal_create(&self, proposal_id: String, req: NewProposalIn, now_ms: i64) -> Result<AckRx, WireError> {
        req.validate()?;
        wire::validate_proposal_id(&proposal_id)?;
        let np = proposals::NewProposal {
            proposal_id,
            thread_id: req.thread_id,
            doc_id: req.doc_id,
            node_id: req.node_id,
            agent_pubkey: self.identity.agent_pubkey,
            base_heads: req.base_heads,
            before_text: req.before_text,
            proposed_text: req.proposed_text,
            created_ms: now_ms,
        };
        Ok(self.queue.enqueue(Box::new(move |tx| proposals::insert(tx, &np))))
    }

    /// Accept / Modify / Dismiss, atomically, with the checks of `proposals::resolve`. The L2 worker (when running) is
    /// woken after COMMIT, because a `proposal_resolved` row is a structural boundary (`ai_resolution`).
    pub fn proposal_resolve(&self, req: ResolveProposalIn, now_ms: i64) -> Result<AckRx, WireError> {
        let v = req.validate()?;
        let human = self.identity.human_pubkey;
        let wake = self.l2_wake.lock().unwrap().clone();
        Ok(self.queue.enqueue_with_post_commit(
            Box::new(move |tx| {
                proposals::resolve(
                    tx,
                    &proposals::ResolveIn {
                        proposal_id: &v.proposal_id,
                        resolution: v.resolution,
                        final_text: v.final_text.as_deref(),
                        change_hash: v.change_hash,
                        observed_node_text: v.observed_node_text.as_deref(),
                        now_ms,
                    },
                    &human,
                )
                .map(|_| ())
            }),
            wake,
        ))
    }

    /// A thread with its first message, authored by the human key.
    pub fn thread_create(&self, thread_id: String, msg_id: String, doc_id: String, node_id: String, body: String, now_ms: i64) -> Result<AckRx, WireError> {
        wire::validate_thread_id(&thread_id)?;
        wire::validate_msg_id(&msg_id)?;
        wire::validate_doc_id(&doc_id)?;
        wire::validate_node_id(&node_id)?;
        let author = self.identity.human_pubkey;
        Ok(self.queue.enqueue(Box::new(move |tx| {
            proposals::thread_create(
                tx,
                &proposals::NewThread { thread_id: &thread_id, msg_id: &msg_id, doc_id: &doc_id, node_id: &node_id, body: &body, author, now_ms },
            )
        })))
    }

    /// A message in a thread (`docs/thread-dag.md` §3). With no `parents` it is a level-1 comment, exactly as
    /// slice A wrote it. With parents it is a level-2 reply: one parent and `reply`, or two or more and `merge`.
    pub fn thread_reply(
        &self,
        msg_id: String,
        thread_id: String,
        body: String,
        parents: Vec<String>,
        kind: Option<String>,
        now_ms: i64,
    ) -> Result<AckRx, WireError> {
        wire::validate_msg_id(&msg_id)?;
        wire::validate_thread_id(&thread_id)?;
        for p in &parents {
            wire::validate_msg_id(p)?;
        }
        let kind: String = match kind.as_deref() {
            None => "reply".to_owned(),
            Some(k @ ("reply" | "merge")) => k.to_owned(),
            Some(other) => {
                return Err(wire::WireError { field: "kind", why: format!("expected 'reply' or 'merge', got {other:?}") })
            }
        };
        let author = self.identity.human_pubkey;
        Ok(self.queue.enqueue(Box::new(move |tx| {
            if parents.is_empty() {
                proposals::thread_reply(tx, &msg_id, &thread_id, &body, &author, now_ms)
            } else {
                let refs: Vec<&str> = parents.iter().map(String::as_str).collect();
                proposals::thread_reply_to(tx, &msg_id, &thread_id, &body, &author, now_ms, &refs, &kind)
            }
        })))
    }

    /// `open` | `resolved`.
    pub fn thread_set_status(&self, thread_id: String, status: String) -> Result<AckRx, WireError> {
        wire::validate_thread_id(&thread_id)?;
        Ok(self.queue.enqueue(Box::new(move |tx| proposals::thread_set_status(tx, &thread_id, &status).map(|_| ()))))
    }

    /// Re-anchor a thread to another live paragraph (the author's own act).
    pub fn thread_move(&self, thread_id: String, node_id: String) -> Result<AckRx, WireError> {
        wire::validate_thread_id(&thread_id)?;
        wire::validate_node_id(&node_id)?;
        Ok(self.queue.enqueue(Box::new(move |tx| proposals::thread_move(tx, &thread_id, &node_id).map(|_| ()))))
    }

    /// The BIP-39 recovery phrase of this vault's identity (guardrail G1: Settings-only, behind a confirm).
    /// Reads through a `query_only` connection, never logs, and hands the `Zeroizing<String>` straight back.
    pub fn export_mnemonic(&self, ks: &dyn KeyStore) -> Result<Zeroizing<String>, VaultError> {
        let conn = open_reader(&self.path, &self.key)?;
        Ok(export_mnemonic(&conn, ks)?)
    }
}

fn batch_has_structural_event(b: &ValidBatch, config: &BurstConfig) -> bool {
    b.rows.iter().any(|r| {
        let Some(op_type) = OpType::from_sql(&r.op_type) else {
            return false;
        };
        let probe = L1Event {
            tx_id: 0,
            kind: EventKind::Change,
            t_ms: r.t_ms,
            node_id: r.node_id.clone(),
            op_type,
            chars_ins: r.chars_ins,
            chars_del: r.chars_del,
            inserted: r.inserted.clone(),
        };
        structural_reason(&probe, config).is_some()
    })
}

/// The most recently created document, if any.
fn latest_doc(conn: &Connection) -> Result<Option<String>, StoreError> {
    Ok(conn
        .query_row("SELECT doc_id FROM docs ORDER BY created_ms DESC, rowid DESC LIMIT 1", [], |r| r.get(0))
        .optional()?)
}
