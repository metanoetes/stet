// The storage port (PROPOSAL §1: "the ONLY place that can mint a DurableAck" is `tauri.ts`).
//
// The two adapters:
//   tauri.ts  the desktop app. Writes go through the Rust write queue and resolve with a `DurableAck` only after
//             the transaction COMMITTED under synchronous=FULL.
//   memory.ts the browser / `vite dev`. Writes resolve with `{ kind: "memory" }`. It CANNOT produce a DurableAck:
//             that type's brand property can only be named inside tauri.ts, so an object literal here does not
//             compile (storage/memory.test.ts has the deliberate `@ts-expect-error`).
//
// `WriteAck` is therefore a union, and the badge (`app/status.ts`) only reads durable on the `durable` branch.
import type { EventsBatch } from "../core/events/derive";
import type { LineageForNodeDto, LineageMilestoneDto, ParagraphMarkDto } from "../core/lineage/ghost";
import type { AgentMode, AgentPassResult, AgentSessionView, AgentSnapshot, AgentSweepResult } from "../core/agent/modes";
import type { ProposalDto, RecipeName, ThreadDto } from "../core/proposals/state";
import type { DocTasteScope, TasteScope, TraitEvidence, TraitState } from "../core/taste/compose";
import type { DurableAck } from "./tauri";

export type { DurableAck, EventsBatch, LineageForNodeDto, LineageMilestoneDto, ParagraphMarkDto, ProposalDto, ThreadDto };
export type { AgentMode, AgentPassResult, AgentSessionView, AgentSnapshot, AgentSweepResult, RecipeName };

/** What the memory adapter resolves a write with. Carries nothing: nothing was saved. */
export interface MemoryAck {
  readonly kind: "memory";
}

export type WriteAck = DurableAck | MemoryAck;

/** The codes the Rust boundary answers with (`store::wire::ApiError`). `code` is the only thing the UI branches on. */
export type ApiErrorCode = "undecryptable" | "quarantined" | "write_failed" | "invalid" | "model" | "refused";

/**
 * The codes a vault *open* can fail with. `model` (a Settings/model-access failure) is excluded by type: it can
 * never be an open failure, so it can never reach the badge through `openFailure()`.
 */
export type OpenFailureCode = Exclude<ApiErrorCode, "model" | "refused">;

/**
 * Why a privileged Settings action cannot run. Honest by construction: the browser dev build has no keychain and no
 * store (`desktop_only`); a desktop vault that failed to open has no keychain handle either (`vault_unavailable`).
 * Settings shows the reason next to every disabled control instead of hiding the controls.
 */
export type SettingsUnavailableReason = "desktop_only" | "vault_unavailable";

/** `model_configs.kind` (`0003_model_configs.sql`; Rust `ProviderKind`). */
export type ProviderKind = "ollama" | "openai-compatible" | "anthropic" | "gemini";

/** The two slots. Different jobs; they never share a default. */
export type ModelConfigId = "background" | "agent";

/** One slot's settings as the UI edits them. Nothing secret is representable here. */
export interface ModelConfig {
  configId: ModelConfigId;
  kind: ProviderKind;
  /** `null` = the provider's documented default endpoint. */
  baseUrl: string | null;
  /** Never invented: picked from the Ollama catalog or typed by the author. Empty only while disabled. */
  modelId: string;
  /** Off until the author turns it on. */
  enabled: boolean;
}

/** What `model_configs` returns (Rust `ModelConfigDto`): the row plus `keyPresent`, asked of the keychain. */
export interface ModelConfigDto extends ModelConfig {
  updatedMs: number;
  keyPresent: boolean;
}

/** `model_set_config`'s argument (Rust `ModelConfigIn`): snake_case like the row, strict. No key field, ever. */
export interface ModelConfigIn {
  config_id: ModelConfigId;
  kind: ProviderKind;
  base_url: string | null;
  model_id: string;
  enabled: boolean;
  updated_ms: number;
}

/** `model_key_status`'s answer (Rust `KeyStatusOut`). A bool; there is no other field it could carry. */
export interface KeyStatus {
  present: boolean;
}

/** One installed Ollama model from `model_catalog` (Rust `CatalogEntry`). */
export interface CatalogEntry {
  name: string;
  sizeBytes: number | null;
  family: string | null;
  parameterSize: string | null;
}

/** `model_test_connection`'s answer (Rust `TestConnectionOut`). `message` never carries a key. */
export interface TestConnectionResult {
  ok: boolean;
  message: string;
  replyPreview: string | null;
}

// ---- the Author Taste Profile (Phase 3 slice B2; Rust `store::taste`) ---------------------------------------------------

/** Why a listed trait is, or is not, in the assembled context. */
export type TraitStatus = "in_context" | "omitted" | "set_aside" | "muted";

/**
 * One trait. `evidence` is pointers into history (`l3_lineage` ids and `tx` ranges), carried for Ghost View (slice C);
 * the panel shows only `evidenceCount` and never renders an id as a link.
 */
export interface TasteTraitDto {
  traitId: number;
  scope: TasteScope;
  docId: string | null;
  statement: string;
  evidence: TraitEvidence;
  evidenceCount: number;
  observedMs: number;
  weight: number;
  state: TraitState;
  stateMs: number | null;
  modelId: string;
  status: TraitStatus;
}

export interface TasteRuleDto {
  ruleId: number;
  scope: TasteScope;
  docId: string | null;
  text: string;
  priority: number;
  createdMs: number;
  retiredMs: number | null;
  /** False once `retiredMs` has passed. A retired rule is still listed: nothing is ever deleted. */
  live: boolean;
}

export interface TasteSettingsDto {
  docId: string;
  docScope: DocTasteScope;
  /**
   * `docs.vault_only` (0007): the author's promise that nothing in this document leaves the app. Read here because it
   * is a column on the same row and shown in the same panel — not because it belongs to the taste profile.
   */
  vaultOnly: boolean;
  globalResetAtMs: number | null;
  docResetAtMs: number | null;
}

/** Rust `core::taste::EffectiveProfile` on the wire: what is actually in force, ordered, with the cap's casualties. */
export interface TasteEffectiveDto {
  traits: { traitId: number; statement: string; pinned: boolean }[];
  rules: { ruleId: number; text: string; priority: number }[];
  /** Muted statements in this document's view: sent to the Layer 3 extractor, never to the Main Agent. */
  negative: { traitId: number; statement: string }[];
  omitted: number;
  omittedIds: number[];
}

/** `taste_profile`'s whole answer. `traits` / `rules` are the ones in this document's view (§4). */
export interface TasteProfileDto {
  traits: TasteTraitDto[];
  rules: TasteRuleDto[];
  settings: TasteSettingsDto;
  effective: TasteEffectiveDto;
}

/** What a taste write answers. `changed: false`: an idempotent call, nothing was written and there is no commit. */
export interface TasteWriteResult {
  changed: boolean;
  commitSeq: number | null;
}

/** A failed storage call. Never thrown by the memory adapter. */
export class StorageError extends Error {
  readonly code: ApiErrorCode;
  constructor(code: ApiErrorCode, message: string) {
    super(`${code}: ${message}`);
    this.name = "StorageError";
    this.code = code;
  }
}

/** The `x-stet-meta` header of `append_change`: snake_case, mirrors `am_changes` columns (Rust: `ChangeMetaIn`). */
export interface ChangeMeta {
  doc_id: string;
  /** Automerge change hash, 64 lowercase hex. */
  hash: string;
  /** Automerge actor id, lowercase hex (random per session). */
  actor: string;
  seq: number;
  /** The change's `author`: the human x-only pubkey, 64 lowercase hex. */
  author: string | null;
  /** Automerge's author-claimed seconds. */
  am_time_s: number;
  deps: string[];
  /** Local wall clock at capture, ms. */
  ingested_ms: number;
  /**
   * The frontier the webview saw AFTER this change (64-hex hashes). With `texts`, this is what stamps the paragraph
   * projection (`0008_node_text`): the change and the text it produced commit in one transaction, so no reader can see
   * one without the other.
   */
  heads: string[];
  /** The paragraphs whose text this change changed, as they read now. Empty for a change that touched no text. */
  texts: ProjectedText[];
}

/** One paragraph as the webview projects it into `node_text` (`docs/HERMES_BRIDGE.md` §6). */
export interface ProjectedText {
  nodeId: string;
  text: string;
  /**
   * Who typed which characters, counted from the document's `ai` / `ai_modified` marks (`0009`). Characters, not
   * percentages: a reader can add them up and check. Snake_case because this rides the `x-stet-meta` JSON, which mirrors
   * the SQL columns.
   */
  attribution: { human_chars: number; ai_chars: number; modified_chars: number };
}

/** What `loadDoc` returns: the latest snapshot (none until compaction exists) and the changes after it, in ingest order. */
export interface LoadedDoc {
  snapshot: Uint8Array | null;
  changes: Uint8Array[];
}

/** The vault's public identity (desktop). Nothing secret is representable here. */
export interface Identity {
  humanPubkey: string;
  agentPubkey: string;
  /** The document to open at launch: the most recently created one, or a fresh id. */
  defaultDocId: string;
}

/** `l2_bursts.close_reason` (`0001_init.sql`). */
export type BurstCloseReason = "pause" | "node_jump" | "enter" | "paste" | "big_delete" | "ai_resolution";

/** Persisted Layer 2 burst returned by the Rust `l2_bursts` command (`store::wire::BurstDto`). */
export interface BurstDto {
  burstId: number;
  docId: string;
  nodeId: string;
  txFirst: number;
  txLast: number;
  tStartMs: number;
  tEndMs: number;
  closeReason: BurstCloseReason;
  charsIns: number;
  charsDel: number;
  delInsRatio: number | null;
  rewriteCount: number;
  stallMs: number;
  highFriction: boolean;
  configJson: string;
}

export interface Storage {
  appendChanges(change: Uint8Array, meta: ChangeMeta): Promise<WriteAck>;
  appendEvents(batch: EventsBatch): Promise<WriteAck>;
  loadDoc(docId: string): Promise<LoadedDoc>;
  /**
   * Persisted Layer 2 bursts for `docId` overlapping `[fromTx, toTx]` (both null/omitted = full range).
   * Computed solely in Rust (`workers::l2`); the browser memory adapter never re-implements chunking and answers `[]`.
   */
  l2Bursts(docId: string, fromTx?: number | null, toTx?: number | null): Promise<BurstDto[]>;

  // ---- Ghost View (Phase 3 slice C): three READS over what the lineage extractor wrote ------------------------------
  // Read-only by construction: each is a `query_only` query in Rust, takes no key, makes no model call and cannot
  // append. Browser: nothing is stored there, so each answers empty (the honest empty states say why).

  /** One paragraph's lineage plus that of every paragraph in its walk (split-from, merged-into), and what became of each. */
  lineageForNode(docId: string, nodeId: string): Promise<LineageForNodeDto>;
  /** The timeline's milestones for `docId`, `txFirst` order. Carries no lineage text. */
  lineageIndex(docId: string): Promise<LineageMilestoneDto[]>;
  /** Per paragraph that has lineage: how many rows it has and the classification of its latest (the gutter's marks). */
  lineageParagraphMap(docId: string): Promise<ParagraphMarkDto[]>;

  /**
   * Resolves once the adapter knows whether it can persist: true when writes will be durable (desktop, vault open),
   * false when the vault could not be opened (see `openFailure`). The browser adapter is always "ready", in memory.
   */
  ready(): Promise<boolean>;
  /** Why `ready()` resolved false, or null. Never `model`: that code cannot be an open failure. */
  openFailure(): OpenFailureCode | null;
  /** The vault's identity (desktop) or null (browser: no keys exist here, by design; the doc stays author-less). */
  identity(): Promise<Identity | null>;

  // ---- Settings (Phase 3) ------------------------------------------------------------------------------------------
  // Privileged actions: they need the OS keychain, the store, or the network, none of which exist in the browser.
  // Every adapter answers `settingsUnavailableReason()` honestly; the panel disables each control and shows the
  // reason. Nothing here ever returns a key: `keyPresent` is a bool, `setModelKey` is write-only, and the only
  // secret that ever crosses back is the recovery phrase from `exportRecoveryPhrase` (guardrail G1: Settings-only,
  // behind a confirm, dropped the moment the reveal is dismissed).

  /** `null` when privileged Settings actions can run; otherwise why not. */
  settingsUnavailableReason(): Promise<SettingsUnavailableReason | null>;
  /** Both slots, `background` then `agent`. Browser: `[]` (the panel still shows the two slots, disabled). */
  modelConfigs(): Promise<ModelConfigDto[]>;
  /** Validate and durably save one slot. Browser: rejects. */
  setModelConfig(cfg: ModelConfigIn): Promise<WriteAck>;
  /** Write an API key to the OS keychain. Write-only: resolves with nothing. Browser: rejects. */
  setModelKey(configId: ModelConfigId, key: string): Promise<void>;
  /** Whether a key exists for the slot. A bool. */
  modelKeyStatus(configId: ModelConfigId): Promise<KeyStatus>;
  /** Remove the slot's key from the keychain. */
  clearModelKey(configId: ModelConfigId): Promise<void>;
  /** Ollama's installed models (`GET {base}/api/tags`), so the author picks one instead of typing an id. */
  modelCatalog(baseUrl: string | null): Promise<CatalogEntry[]>;
  /** One real round trip with the configured endpoint; `ok: false` carries the redacted reason. */
  testModelConnection(configId: ModelConfigId): Promise<TestConnectionResult>;
  /** The BIP-39 recovery phrase. The ONLY secret that crosses back; the caller drops it on dismiss. */
  exportRecoveryPhrase(): Promise<string>;

  // ---- The Author Taste Profile (Phase 3 slice B2) -----------------------------------------------------------------
  // Nothing here deletes. A reset moves a watermark, a mute is a state, a retired rule keeps its row, and every write
  // answers `{ changed, commitSeq }` so an idempotent call is never reported as a write. Browser: `tasteProfile`
  // answers an empty profile (nothing is stored there) and every write rejects.

  /** Everything the panel needs for `docId`: traits and rules in its view, its scope and watermarks, the effective profile. */
  tasteProfile(docId: string): Promise<TasteProfileDto>;
  /** Pin / unpin / mute / unmute: `state` is the state the trait should end in (`active` undoes a pin or a mute). */
  tasteSetTraitState(docId: string, traitId: number, state: TraitState): Promise<TasteWriteResult>;
  /** Add an Author Rule. `scope` is explicit: a rule never silently follows the document's scope. */
  tasteAddRule(docId: string, scope: TasteScope, text: string, priority: number): Promise<TasteWriteResult>;
  /** Soft retire: sets `retiredMs`; the row stays. */
  tasteRetireRule(ruleId: number): Promise<TasteWriteResult>;
  /** Move a watermark. `global` takes no document; `document` needs one. Deletes nothing. */
  tasteReset(scope: TasteScope, docId?: string): Promise<TasteWriteResult>;
  /** `global` | `document_only` | `excluded`. Settable before the document's first keystroke. */
  docSetTasteScope(docId: string, scope: DocTasteScope): Promise<TasteWriteResult>;
  /**
   * The per-document promise that nothing leaves the app (`0007`). Refused in Rust at every outbound door — this call
   * only records it. `changed: false` when it already had that value.
   */
  docSetVaultOnly(docId: string, vaultOnly: boolean): Promise<TasteWriteResult>;

  // ---- The margin (Phase 4 slice A) -------------------------------------------------------------------------------
  // Proposals and threads are private rows, never in the CRDT. NOTHING here writes the document: a proposal is a row,
  // and `proposalResolve` records a change the webview already applied and persisted. A request the rules refuse
  // (stale, already resolved, not human-authored) rejects with code `refused`; the storage badge never hears of it.
  // Browser: nothing is stored, reads answer empty, writes reject `desktop_only`.

  /** Every proposal of `docId`, oldest first, resolved and stale ones included (history). Staleness is NOT in the answer. */
  proposalList(docId: string): Promise<ProposalDto[]>;
  /** Every thread of `docId` with its messages. */
  threadList(docId: string): Promise<ThreadDto[]>;
  /** Store a proposal whose text the caller already has (the agent's tool call, slice 4B). No model is involved. */
  proposalCreate(req: ProposalCreateReq): Promise<MarginWriteResult>;
  /** Ask the Main Writing Agent about a paragraph. Rejects `model` when AI is off / unconfigured. */
  proposalRequest(req: ProposalRequestReq): Promise<ProposalDto>;
  /** A NEW proposal for the paragraph as it is now. The stale row is left exactly as it was. */
  proposalRecompute(req: ProposalRecomputeReq): Promise<ProposalDto>;
  /** Accept / Modify / Dismiss. For the first two the change must already be applied and persisted. */
  proposalResolve(req: ProposalResolveReq): Promise<WriteAck>;
  threadCreate(docId: string, nodeId: string, body: string): Promise<MarginWriteResult>;
  /**
   * A message in a thread (`docs/thread-dag.md` §3). No parents: a level-1 comment. With parents: a level-2 reply
   * (`reply` with one, `merge` with two or more).
   */
  threadReply(threadId: string, body: string, parents?: readonly string[], kind?: "reply" | "merge"): Promise<MarginWriteResult>;
  threadSetStatus(threadId: string, status: "open" | "resolved"): Promise<WriteAck>;
  /** Re-anchor a thread to another live paragraph (the author's own act: how a comment moves to the other half of a split). */
  threadMove(threadId: string, nodeId: string): Promise<WriteAck>;

  // ---- The margin agent (Phase 4 slice B) -------------------------------------------------------------------------
  // Mode and muted recipes are per document, in Rust's memory for the life of the process: never in the CRDT, never in a
  // row. A pass produces at most one proposal ROW; nothing here can write the document. Browser: there is no agent, so
  // the session reads as Summoned and every write rejects `desktop_only`.
  //
  // These calls do NOT queue behind the write chain (a model call can take a minute, and the author's typing must not
  // wait for it; `agentCancel` must reach a sweep that is running). Callers therefore wait for their own pending write
  // to be acknowledged before asking a pass, so Rust has the paragraphs the snapshot names.

  agentSession(docId: string): Promise<AgentSessionView>;
  agentSetMode(docId: string, mode: AgentMode): Promise<AgentSessionView>;
  /** The one-click mute on a card: that recipe stays quiet for that document for the session, in every mode. */
  agentSetRecipeMuted(docId: string, recipe: RecipeName, muted: boolean): Promise<AgentSessionView>;
  /** One Active-mode pass: at most one card, usually none. The answer says why when nothing happened. */
  agentPass(snapshot: AgentSnapshot): Promise<AgentPassResult>;
  /** Whole-Work Upgrade: manual, Summoned only. `profile` is whose recipe list the sweep walks with. At most five cards. */
  agentWholeWork(snapshot: AgentSnapshot, profile: Exclude<AgentMode, "summoned">): Promise<AgentSweepResult>;
  /** Stop a running sweep after the turn in flight; the cards already made stay. `false` = nothing was running. */
  agentCancel(docId: string): Promise<boolean>;
}

/** What a margin write that mints an id answers (Rust `MarginWriteOut`). */
export interface MarginWriteResult {
  id: string;
  commitSeq: number;
}

/** Rust `NewProposalIn` (snake_case, strict). */
export interface ProposalCreateReq {
  doc_id: string;
  node_id: string;
  thread_id: string | null;
  base_heads: string[];
  before_text: string;
  proposed_text: string;
}

/** Rust `ProposalRequestIn`. `thread_id` null = the instruction opens a new thread. `context` is already-composed author context. */
export interface ProposalRequestReq {
  doc_id: string;
  node_id: string;
  thread_id: string | null;
  instruction: string;
  base_heads: string[];
  before_text: string;
  context: string | null;
}

/** Rust `RecomputeIn`: the paragraph and heads as they are NOW. */
export interface ProposalRecomputeReq {
  proposal_id: string;
  node_id: string;
  base_heads: string[];
  before_text: string;
  context: string | null;
}

/** Rust `ResolveProposalIn`. */
export interface ProposalResolveReq {
  proposal_id: string;
  resolution: "accepted" | "modified" | "dismissed";
  final_text: string | null;
  change_hash: string | null;
  observed_node_text: string | null;
}
