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
import { decodeDocFrame } from "./frame";
import type { BurstDto, ChangeMeta, Identity, LoadedDoc, Storage, WriteAck } from "./port";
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

function toStorageError(e: unknown): StorageError {
  if (e instanceof StorageError) return e;
  if (typeof e === "object" && e !== null && "code" in e && "message" in e) {
    const { code, message } = e as ErrorOut;
    if (code === "undecryptable" || code === "quarantined" || code === "write_failed" || code === "invalid") {
      return new StorageError(code, String(message));
    }
  }
  // Not our error shape: the IPC layer itself failed (deserialisation, a missing command, a dead webview).
  return new StorageError("invalid", e instanceof Error ? e.message : String(e));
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
  private _openFailure: ApiErrorCode | null = null;
  private _identity: Identity | null = null;

  constructor(private readonly invokeImpl: InvokeFn) {}

  private call<T>(cmd: string, args?: InvokeArgs, options?: InvokeOptions): Promise<T> {
    const run = () => this.invokeImpl<T>(cmd, args, options).catch((e: unknown) => {
      throw toStorageError(e);
    });
    const next = this.tail.then(run, run);
    this.tail = next.catch(() => undefined);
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

  ready(): Promise<boolean> {
    this.readyOnce ??= this.call<IdentityOut>("identity_status").then(
      (id) => {
        this._identity = id;
        return true;
      },
      (e: unknown) => {
        const err = toStorageError(e);
        this._openFailure = err.code === "write_failed" || err.code === "invalid" ? "quarantined" : err.code;
        return false;
      },
    );
    return this.readyOnce;
  }

  openFailure(): ApiErrorCode | null {
    return this._openFailure;
  }

  async identity(): Promise<Identity | null> {
    await this.ready();
    return this._identity;
  }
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
