// Persistence: turn a `LocalChange` into the two storage writes, in the turn the change was made.
//
// Order matters and is the whole point of this file:
//   1. `appendChanges(bytes, meta)` is CALLED first, synchronously, before anything is derived or awaited. The
//      bytes are the primary record (PROPOSAL §2); if the process dies right after this line, the change is on
//      its way to disk.
//   2. The derived Layer 1 batch (`patchesToL1Events`, pure) is computed and `appendEvents` is called, still
//      synchronously. If the deriver throws, the change is still stored and the badge is told: the rows are
//      rebuildable from the bytes, a lost change is not.
//   3. Only the promises' RESULTS move the badge (`StorageEvent` -> `reduceStorage`). Nothing here sets state
//      optimistically, and nothing here waits: no await, no timer, on the write path.
//
// The desktop adapter serialises the two invokes (see storage/tauri.ts), so the events batch can never reach
// SQLite before the change it describes.
import * as A from "@automerge/automerge/slim";
import { patchesToL1Events, preEntriesOf } from "../core/events/derive";
import type { EventsBatch, L1Row } from "../core/events/derive";
import { plainAnchors } from "../core/schema/doc";
import { StorageError } from "../storage/port";
import type { ChangeMeta, Storage, WriteAck } from "../storage/port";
import type { StorageEvent } from "../app/status";
import { paraField } from "./paraField";
import type { LocalChange } from "./session";

export interface ChangeDescription {
  bytes: Uint8Array;
  meta: ChangeMeta;
}

/** The change's bytes and the metadata Rust stores beside them, read from the document after the change landed. */
export function describeChange(c: LocalChange, nowMs: number): ChangeDescription {
  const bytes = A.getLastLocalChange(c.after);
  if (!bytes) throw new Error("no local change to describe");
  const m = A.decodeChange(bytes);
  return {
    bytes,
    meta: {
      doc_id: c.after.doc_id.toString(),
      hash: m.hash,
      actor: m.actor,
      seq: m.seq,
      author: m.author,
      am_time_s: m.time,
      deps: [...m.deps],
      ingested_ms: nowMs,
    },
  };
}

export interface PersistDeps {
  storage: Storage;
  /** The human author's x-only pubkey. The document was initialised with it as `author`; every row is stamped with it. */
  actorPubkey: string;
  now: () => number;
  /** Every ack and every failure, for the badge. Nothing else is reported. */
  onEvent: (e: StorageEvent) => void;
  /** Optional observer for the in-memory replay timeline (`EditorPane`), receiving the change bytes and derived L1 rows. */
  onRecordedStep?: (bytes: Uint8Array, rows: readonly L1Row[]) => void;
}

/** The editor's pre/post maps for this change: from the CodeMirror transaction when there is one, else from the documents. */
export function deriveEvents(c: LocalChange, deps: Pick<PersistDeps, "actorPubkey" | "now">): EventsBatch {
  const tr = c.tr;
  const plan = tr?.state.field(paraField, false)?.plan ?? null;
  const userEvent = tr?.isUserEvent("input.paste") ? "paste" : tr?.isUserEvent("delete.cut") ? "cut" : undefined;
  // Only an edit has a CodeMirror post map (exact even with a remote change merged but not pulled). An anchor-only
  // change has no rows; for it `doc.body` is the exact post text.
  const postMap = tr && plan ? { text: tr.newDoc.toString(), paras: plan.paras } : undefined;
  return patchesToL1Events(c.after, c.patches, {
    actorPubkey: deps.actorPubkey,
    tMs: deps.now(),
    nodeMap: {
      text: tr ? tr.startState.doc.toString() : (c.before.body ?? ""),
      paras: tr ? (tr.startState.field(paraField, false)?.paras ?? preEntriesOf(c.before)) : preEntriesOf(c.before),
      anchors: plainAnchors(c.before),
    },
    ...(postMap ? { postMap } : {}),
    ...(userEvent ? { userEvent } : {}),
  });
}

const messageOf = (e: unknown) => (e instanceof Error ? e.message : String(e));
type ErrorCode = Extract<StorageEvent, { type: "error" }>["code"];
const codeOf = (e: unknown): ErrorCode => {
  if (!(e instanceof StorageError)) return "invalid";
  // `model` is a Settings-only failure code (Phase 3) and cannot arise on the write path. If it ever did, the
  // contract is broken, and "invalid" is the badge's word for that (it quarantines, never "Saved").
  return e.code === "model" ? "invalid" : e.code;
};

function watch(p: Promise<WriteAck>, deps: PersistDeps): void {
  void p.then(
    (ack) => deps.onEvent({ type: "ack", ack }),
    (e: unknown) => deps.onEvent({ type: "error", code: codeOf(e), message: messageOf(e) }),
  );
}

export function persistChange(c: LocalChange, deps: PersistDeps): void {
  let desc: ChangeDescription;
  try {
    desc = describeChange(c, deps.now());
  } catch (e) {
    deps.onEvent({ type: "error", code: "invalid", message: messageOf(e) });
    return;
  }
  // 1. The bytes first. If this throws synchronously the adapter is broken and nothing was written.
  let write: Promise<WriteAck>;
  try {
    write = deps.storage.appendChanges(desc.bytes, desc.meta);
  } catch (e) {
    deps.onEvent({ type: "error", code: "invalid", message: messageOf(e) });
    return;
  }
  watch(write, deps);

  // 2. The derived rows, still synchronously.
  let batch: EventsBatch;
  try {
    batch = deriveEvents(c, deps);
  } catch (e) {
    deps.onEvent({ type: "error", code: "invalid", message: messageOf(e) });
    return;
  }
  deps.onRecordedStep?.(desc.bytes, batch.rows);
  if (batch.rows.length === 0 && batch.births.length === 0 && batch.ends.length === 0) return;
  try {
    watch(deps.storage.appendEvents(batch), deps);
  } catch (e) {
    deps.onEvent({ type: "error", code: "invalid", message: messageOf(e) });
  }
}
