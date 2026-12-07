// The desktop storage adapter. THE ONLY MODULE THAT CAN MINT A `DurableAck`.
//
// How that is enforced by type, not by comment: the brand property `__brand` has the type of `DURABLE`, a
// `unique symbol` whose const declaration is private to this file. An object literal anywhere else either omits
// `__brand` (error: property missing) or cannot name it (error: cannot find name). See `memory.test.ts`.
//
// A `DurableAck` is minted ONLY from what the Rust queue returns: `append_change` / `append_events` answer
// `{ commitSeq }` after their transaction committed under synchronous=FULL (`store::queue`). A response that is not
// a positive integer is a contract violation and throws; it never becomes an ack.
//
// Ordering. Two invokes are two IPC requests, and the Rust queue is FIFO only once they arrive. `append_events`
// for change N must not reach SQLite before change N's `append_change` (FK on change_hash) or before change N-1's
// events (a node cannot end before it is born). So every invoke goes through one promise chain: the next request
// is issued only after the previous one settled. No timers anywhere on this path; the editor never awaits any of it.
import { invoke } from "@tauri-apps/api/core";
import type { InvokeArgs, InvokeOptions } from "@tauri-apps/api/core";
import { MODE_ORDER } from "../core/agent/modes";
import { decodeDocFrame } from "./frame";
import type {
  AgentMode,
  AgentPassResult,
  AgentSessionView,
  AgentSnapshot,
  AgentSweepResult,
  BurstDto,
  CatalogEntry,
  ChangeMeta,
  Identity,
  KeyStatus,
  LineageForNodeDto,
  LineageMilestoneDto,
  LoadedDoc,
  MarginWriteResult,
  ModelConfigDto,
  ModelConfigId,
  ModelConfigIn,
  OpenFailureCode,
  ParagraphMarkDto,
  ProposalCreateReq,
  ProposalDto,
  ProposalRecomputeReq,
  ProposalRequestReq,
  ProposalResolveReq,
  RecipeName,
  ThreadDto,
  SettingsUnavailableReason,
  Storage,
  TasteProfileDto,
  TasteWriteResult,
  TestConnectionResult,
  WriteAck,
} from "./port";
import type { DocTasteScope, TasteScope, TraitState } from "../core/taste/compose";
import { StorageError } from "./port";
import type { ApiErrorCode, EventsBatch } from "./port";

/** Private on purpose: see the module comment. */
const DURABLE: unique symbol = Symbol("DurableAck");

/** Proof that a write committed (fsynced) in the desktop vault. Constructible only in this file. */
export type DurableAck = { readonly kind: "durable"; readonly commitSeq: number; readonly __brand: typeof DURABLE };

/** The Rust side's `{ commitSeq }`. */
interface AckOut {
  commitSeq: number;
}

interface IdentityOut {
  humanPubkey: string;
  agentPubkey: string;
  defaultDocId: string;
}

/** What `invoke` rejects with when a command returned `Err(ApiError)`. */
interface ErrorOut {
  code: ApiErrorCode;
  message: string;
}

const META_HEADER = "x-stet-meta";

export type InvokeFn = <T>(cmd: string, args?: InvokeArgs, options?: InvokeOptions) => Promise<T>;

const API_ERROR_CODES: readonly ApiErrorCode[] = ["undecryptable", "quarantined", "write_failed", "invalid", "model", "refused"];

function toStorageError(e: unknown): StorageError {
  if (e instanceof StorageError) return e;
  if (typeof e === "object" && e !== null && "code" in e && "message" in e) {
    const { code, message } = e as ErrorOut;
    if ((API_ERROR_CODES as readonly string[]).includes(code)) {
      return new StorageError(code, String(message));
    }
  }
  // Not our error shape: the IPC layer itself failed (deserialisation, a missing command, a dead webview).
  return new StorageError("invalid", e instanceof Error ? e.message : String(e));
}

/** A taste write's `{ changed, commitSeq }`. `changed` and a commit sequence must agree, or it is a contract violation. */
function tasteWriteResult(out: TasteWriteResult): TasteWriteResult {
  if (typeof out !== "object" || out === null || typeof out.changed !== "boolean") {
    throw new StorageError("invalid", "a taste write did not answer { changed, commitSeq }");
  }
  const hasSeq = Number.isInteger(out.commitSeq) && (out.commitSeq as number) > 0;
  if (out.changed !== hasSeq) throw new StorageError("invalid", "a taste write answered changed without a commit, or a commit without a change");
  return { changed: out.changed, commitSeq: hasSeq ? (out.commitSeq as number) : null };
}

/** A `{ commitSeq }` from Rust, or an error. Never an ack for anything else. */
function mintAck(out: AckOut): DurableAck {
  if (typeof out !== "object" || out === null || !Number.isInteger(out.commitSeq) || out.commitSeq <= 0) {
    throw new StorageError("invalid", `append answered ${JSON.stringify(out)} instead of { commitSeq: <positive integer> }`);
  }
  return { kind: "durable", commitSeq: out.commitSeq, __brand: DURABLE };
}

class TauriStorage implements Storage {
  /** The serialization chain. Never rejects; each link waits for the previous one. */
  private tail: Promise<unknown> = Promise.resolve();
  private readyOnce: Promise<boolean> | null = null;
  private _openFailure: OpenFailureCode | null = null;
  private _identity: Identity | null = null;

  constructor(private readonly invokeImpl: InvokeFn) {}

  private call<T>(cmd: string, args?: InvokeArgs, options?: InvokeOptions): Promise<T> {
    const run = () => this.invokeImpl<T>(cmd, args, options).catch((e: unknown) => {
      throw toStorageError(e);
    });
    const next = this.tail.then(run, run);
    // The chain retains nothing a call returned (an ack, a catalog, a recovery phrase): settled, value dropped.
    this.tail = next.then(
      () => undefined,
      () => undefined,
    );
    return next;
  }

  appendChanges(change: Uint8Array, meta: ChangeMeta): Promise<WriteAck> {
    if (change.byteLength === 0) return Promise.reject(new StorageError("invalid", "an empty change"));
    // The bytes are the raw IPC body (never a JSON number array); the metadata rides in a header.
    return this.call<AckOut>("append_change", change, { headers: { [META_HEADER]: JSON.stringify(meta) } }).then(mintAck);
  }

  appendEvents(batch: EventsBatch): Promise<WriteAck> {
    return this.call<AckOut>("append_events", { batch: { ...batch } as Record<string, unknown> }).then(mintAck);
  }

  async loadDoc(docId: string): Promise<LoadedDoc> {
    const buffer = await this.call<ArrayBuffer>("load_doc", { docId });
    if (!(buffer instanceof ArrayBuffer)) throw new StorageError("invalid", "load_doc did not answer raw bytes");
    return decodeDocFrame(new Uint8Array(buffer));
  }

  async l2Bursts(docId: string, fromTx: number | null = null, toTx: number | null = null): Promise<BurstDto[]> {
    const out = await this.call<BurstDto[]>("l2_bursts", { docId, fromTx, toTx });
    if (!Array.isArray(out)) throw new StorageError("invalid", "l2_bursts did not answer an array");
    return out;
  }

  // ---- Ghost View (Phase 3 slice C): reads. Argument names are the Rust parameters in camelCase. -----------------------

  async lineageForNode(docId: string, nodeId: string): Promise<LineageForNodeDto> {
    const out = await this.call<LineageForNodeDto>("lineage_for_node", { docId, nodeId });
    if (typeof out !== "object" || out === null || typeof out.nodeId !== "string" || !Array.isArray(out.lineage) || !Array.isArray(out.nodes)) {
      throw new StorageError("invalid", "lineage_for_node did not answer { nodeId, lineage, nodes }");
    }
    return out;
  }

  async lineageIndex(docId: string): Promise<LineageMilestoneDto[]> {
    const out = await this.call<LineageMilestoneDto[]>("lineage_index", { docId });
    if (!Array.isArray(out)) throw new StorageError("invalid", "lineage_index did not answer an array");
    return out;
  }

  async lineageParagraphMap(docId: string): Promise<ParagraphMarkDto[]> {
    const out = await this.call<ParagraphMarkDto[]>("lineage_paragraph_map", { docId });
    if (!Array.isArray(out)) throw new StorageError("invalid", "lineage_paragraph_map did not answer an array");
    return out;
  }

  ready(): Promise<boolean> {
    this.readyOnce ??= this.call<IdentityOut>("identity_status").then(
      (id) => {
        this._identity = id;
        return true;
      },
      (e: unknown) => {
        const err = toStorageError(e);
        // `model` can never be an open failure; anything unexpected is treated as a vault that cannot be trusted.
        this._openFailure =
          err.code === "undecryptable" || err.code === "quarantined" ? err.code : "quarantined";
        return false;
      },
    );
    return this.readyOnce;
  }

  openFailure(): OpenFailureCode | null {
    return this._openFailure;
  }

  async identity(): Promise<Identity | null> {
    await this.ready();
    return this._identity;
  }

  // ---- Settings (Phase 3) ------------------------------------------------------------------------------------------
  // Argument names are the Rust parameters in camelCase (`configId`, `baseUrl`, `cfg`, `req`). The key is passed
  // once inside `req` and never kept: the component clears its input right after the call, this object is garbage
  // after the invoke settles, and the chain above drops settled values.

  async settingsUnavailableReason(): Promise<SettingsUnavailableReason | null> {
    return (await this.ready()) ? null : "vault_unavailable";
  }

  async modelConfigs(): Promise<ModelConfigDto[]> {
    const out = await this.call<ModelConfigDto[]>("model_configs");
    if (!Array.isArray(out)) throw new StorageError("invalid", "model_configs did not answer an array");
    return out;
  }

  setModelConfig(cfg: ModelConfigIn): Promise<WriteAck> {
    return this.call<AckOut>("model_set_config", { cfg: { ...cfg } as Record<string, unknown> }).then(mintAck);
  }

  async setModelKey(configId: ModelConfigId, key: string): Promise<void> {
    if (key.length === 0) throw new StorageError("invalid", "an empty API key");
    await this.call<null>("model_set_key", { req: { config_id: configId, key } });
  }

  async modelKeyStatus(configId: ModelConfigId): Promise<KeyStatus> {
    const out = await this.call<KeyStatus>("model_key_status", { configId });
    if (typeof out !== "object" || out === null || typeof out.present !== "boolean") {
      throw new StorageError("invalid", "model_key_status did not answer { present }");
    }
    // Only the bool is kept: a response that somehow carried more is not passed on.
    return { present: out.present };
  }

  async clearModelKey(configId: ModelConfigId): Promise<void> {
    await this.call<null>("model_clear_key", { configId });
  }

  async modelCatalog(baseUrl: string | null): Promise<CatalogEntry[]> {
    const out = await this.call<CatalogEntry[]>("model_catalog", { baseUrl });
    if (!Array.isArray(out)) throw new StorageError("invalid", "model_catalog did not answer an array");
    return out;
  }

  async testModelConnection(configId: ModelConfigId): Promise<TestConnectionResult> {
    const out = await this.call<TestConnectionResult>("model_test_connection", { configId });
    if (typeof out !== "object" || out === null || typeof out.ok !== "boolean" || typeof out.message !== "string") {
      throw new StorageError("invalid", "model_test_connection did not answer { ok, message }");
    }
    return { ok: out.ok, message: out.message, replyPreview: typeof out.replyPreview === "string" ? out.replyPreview : null };
  }

  async exportRecoveryPhrase(): Promise<string> {
    const out = await this.call<string>("export_recovery_phrase");
    if (typeof out !== "string" || out.length === 0) throw new StorageError("invalid", "export_recovery_phrase did not answer a phrase");
    return out;
  }

  // ---- The Author Taste Profile (Phase 3 slice B2) -----------------------------------------------------------------
  // Argument names are the Rust parameters in camelCase (`docId`, `traitId`, `ruleId`). Nothing here is a DurableAck:
  // the answer is `{ changed, commitSeq }`, and `changed: false` carries no commit at all.

  async tasteProfile(docId: string): Promise<TasteProfileDto> {
    const out = await this.call<TasteProfileDto>("taste_profile", { docId });
    if (
      typeof out !== "object" ||
      out === null ||
      !Array.isArray(out.traits) ||
      !Array.isArray(out.rules) ||
      typeof out.settings !== "object" ||
      typeof out.effective !== "object"
    ) {
      throw new StorageError("invalid", "taste_profile did not answer { traits, rules, settings, effective }");
    }
    return out;
  }

  tasteSetTraitState(docId: string, traitId: number, state: TraitState): Promise<TasteWriteResult> {
    return this.call<TasteWriteResult>("taste_set_trait_state", { docId, traitId, state }).then(tasteWriteResult);
  }

  tasteAddRule(docId: string, scope: TasteScope, text: string, priority: number): Promise<TasteWriteResult> {
    return this.call<TasteWriteResult>("taste_add_rule", { docId, scope, text, priority }).then(tasteWriteResult);
  }

  tasteRetireRule(ruleId: number): Promise<TasteWriteResult> {
    return this.call<TasteWriteResult>("taste_retire_rule", { ruleId }).then(tasteWriteResult);
  }

  tasteReset(scope: TasteScope, docId?: string): Promise<TasteWriteResult> {
    // `docId` is sent as null (not omitted) for a global reset: Rust's `Option<String>` reads both the same way, and
    // an explicit null keeps the call's shape identical in the two cases.
    return this.call<TasteWriteResult>("taste_reset", { scope, docId: docId ?? null }).then(tasteWriteResult);
  }

  docSetTasteScope(docId: string, scope: DocTasteScope): Promise<TasteWriteResult> {
    return this.call<TasteWriteResult>("doc_set_taste_scope", { docId, scope }).then(tasteWriteResult);
  }

  docSetVaultOnly(docId: string, vaultOnly: boolean): Promise<TasteWriteResult> {
    return this.call<TasteWriteResult>("doc_set_vault_only", { docId, vaultOnly }).then(tasteWriteResult);
  }

  // ---- The margin (Phase 4 slice A) --------------------------------------------------------------------------------
  // Reads answer plain DTOs. Requests ride in `req` with snake_case keys (Rust's `deny_unknown_fields` structs); plain
  // arguments are camelCase like every other command. Resolutions answer `{ commitSeq }` and mint a durable ack; the
  // rows they write are committed under synchronous=FULL like every other write.

  async proposalList(docId: string): Promise<ProposalDto[]> {
    const out = await this.call<ProposalDto[]>("proposal_list", { docId });
    if (!Array.isArray(out)) throw new StorageError("invalid", "proposal_list did not answer an array");
    return out;
  }

  async threadList(docId: string): Promise<ThreadDto[]> {
    const out = await this.call<ThreadDto[]>("thread_list", { docId });
    if (!Array.isArray(out)) throw new StorageError("invalid", "thread_list did not answer an array");
    return out;
  }

  proposalCreate(req: ProposalCreateReq): Promise<MarginWriteResult> {
    return this.call<MarginWriteResult>("proposal_create", { req: { ...req } }).then(marginWrite);
  }

  // OFF the serialisation chain, like the agent's six. These two are MODEL calls (a minute, two on a retry); on the chain
  // they queued every keystroke's `append_change` behind them, so the badge sat silent while the author typed into a
  // document that was not persisting. The chain exists for ordering `append_change` against `append_events`, and a model
  // call is not part of that order. The pane awaits its own pending write before asking (`lastPersist`), so Rust already
  // has the paragraph and its birth events when the command inserts a row that references them.
  proposalRequest(req: ProposalRequestReq): Promise<ProposalDto> {
    return this.detached<ProposalDto>("proposal_request", { req: { ...req } }).then(oneProposal);
  }

  proposalRecompute(req: ProposalRecomputeReq): Promise<ProposalDto> {
    return this.detached<ProposalDto>("proposal_recompute", { req: { ...req } }).then(oneProposal);
  }

  proposalResolve(req: ProposalResolveReq): Promise<WriteAck> {
    return this.call<AckOut>("proposal_resolve", { req: { ...req } }).then(mintAck);
  }

  threadCreate(docId: string, nodeId: string, body: string): Promise<MarginWriteResult> {
    return this.call<MarginWriteResult>("thread_create", { docId, nodeId, body }).then(marginWrite);
  }

  /**
   * A message in a thread (`docs/thread-dag.md` §3). No parents: a level-1 comment on the paragraph. One parent
   * with `reply`, or two or more with `merge`: a level-2 reply.
   */
  threadReply(threadId: string, body: string, parents: readonly string[] = [], kind?: "reply" | "merge"): Promise<MarginWriteResult> {
    const args: Record<string, unknown> = { threadId, body };
    if (parents.length > 0) args.parents = [...parents];
    if (kind && parents.length > 0) args.kind = kind;
    return this.call<MarginWriteResult>("thread_reply", args).then(marginWrite);
  }

  threadSetStatus(threadId: string, status: "open" | "resolved"): Promise<WriteAck> {
    return this.call<AckOut>("thread_set_status", { threadId, status }).then(mintAck);
  }

  threadMove(threadId: string, nodeId: string): Promise<WriteAck> {
    return this.call<AckOut>("thread_move", { threadId, nodeId }).then(mintAck);
  }

  // ---- The margin agent (Phase 4 slice B) --------------------------------------------------------------------------
  // OFF the serialisation chain, on purpose. The chain exists so `append_events` for change N cannot overtake
  // `append_change` N; none of these touch that order. What they must NOT do is sit on it: a pass is a model call that can
  // take a minute, and every keystroke's persistence would queue behind it. `agent_cancel` would queue behind the very
  // sweep it is meant to stop. The pane waits for its own pending write before it asks a pass (`lastPersist`), so Rust
  // already has every paragraph the snapshot names.

  private detached<T>(cmd: string, args: InvokeArgs): Promise<T> {
    return this.invokeImpl<T>(cmd, args).catch((e: unknown) => {
      throw toStorageError(e);
    });
  }

  agentSession(docId: string): Promise<AgentSessionView> {
    return this.detached<AgentSessionView>("agent_session", { docId }).then(sessionView);
  }

  agentSetMode(docId: string, mode: AgentMode): Promise<AgentSessionView> {
    return this.detached<AgentSessionView>("agent_set_mode", { docId, mode }).then(sessionView);
  }

  agentSetRecipeMuted(docId: string, recipe: RecipeName, muted: boolean): Promise<AgentSessionView> {
    return this.detached<AgentSessionView>("agent_set_recipe_muted", { docId, recipe, muted }).then(sessionView);
  }

  agentPass(snapshot: AgentSnapshot): Promise<AgentPassResult> {
    return this.detached<AgentPassResult>("agent_pass", { req: { ...snapshot } }).then(passResult);
  }

  agentWholeWork(snapshot: AgentSnapshot, profile: Exclude<AgentMode, "summoned">): Promise<AgentSweepResult> {
    return this.detached<AgentSweepResult>("agent_whole_work", { req: { ...snapshot }, profile }).then(sweepResult);
  }

  async agentCancel(docId: string): Promise<boolean> {
    const out = await this.detached<boolean>("agent_cancel", { docId });
    if (typeof out !== "boolean") throw new StorageError("invalid", "agent_cancel did not answer a boolean");
    return out;
  }
}

function sessionView(out: AgentSessionView): AgentSessionView {
  if (typeof out !== "object" || out === null || !MODE_ORDER.includes(out.mode) || !Array.isArray(out.mutedRecipes)) {
    throw new StorageError("invalid", "the agent session answer is not { mode, mutedRecipes, … }");
  }
  return out;
}

function passResult(out: AgentPassResult): AgentPassResult {
  if (typeof out !== "object" || out === null || typeof out.fired !== "number" || !Array.isArray(out.held)) {
    throw new StorageError("invalid", "agent_pass did not answer a pass report");
  }
  return out;
}

function sweepResult(out: AgentSweepResult): AgentSweepResult {
  if (typeof out !== "object" || out === null || typeof out.cards !== "number" || !Array.isArray(out.turns)) {
    throw new StorageError("invalid", "agent_whole_work did not answer a sweep report");
  }
  return out;
}

/** `{ id, commitSeq }` from a margin write that minted an id; anything else is a contract violation. */
function marginWrite(out: MarginWriteResult): MarginWriteResult {
  if (typeof out !== "object" || out === null || typeof out.id !== "string" || !Number.isInteger(out.commitSeq) || out.commitSeq <= 0) {
    throw new StorageError("invalid", "a margin write did not answer { id, commitSeq }");
  }
  return { id: out.id, commitSeq: out.commitSeq };
}

function oneProposal(out: ProposalDto): ProposalDto {
  if (typeof out !== "object" || out === null || typeof out.proposalId !== "string" || !Array.isArray(out.baseHeads)) {
    throw new StorageError("invalid", "the proposal command did not answer a proposal");
  }
  return out;
}

/** Build the adapter over `invokeImpl`; only tests pass a fake. */
export function createTauriStorage(invokeImpl: InvokeFn = invoke): Storage {
  return new TauriStorage(invokeImpl);
}

/** True inside a Tauri webview (`window.__TAURI_INTERNALS__` is injected by the runtime before any app code runs). */
export function isTauriHost(g: typeof globalThis = globalThis): boolean {
  return typeof (g as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ === "object";
}

/** The one the app uses. */
export const tauriStorage: Storage = createTauriStorage();
