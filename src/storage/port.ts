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
import type { DurableAck } from "./tauri";

export type { DurableAck, EventsBatch };

/** What the memory adapter resolves a write with. Carries nothing: nothing was saved. */
export interface MemoryAck {
  readonly kind: "memory";
}

export type WriteAck = DurableAck | MemoryAck;

/** The codes the Rust boundary answers with (`store::wire::ApiError`). `code` is the only thing the UI branches on. */
export type ApiErrorCode = "undecryptable" | "quarantined" | "write_failed" | "invalid";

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
  /**
   * Resolves once the adapter knows whether it can persist: true when writes will be durable (desktop, vault open),
   * false when the vault could not be opened (see `openFailure`). The browser adapter is always "ready", in memory.
   */
  ready(): Promise<boolean>;
  /** Why `ready()` resolved false, or null. */
  openFailure(): ApiErrorCode | null;
  /** The vault's identity (desktop) or null (browser: no keys exist here, by design; the doc stays author-less). */
  identity(): Promise<Identity | null>;
}
