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
import { paraEntriesOf, patchesToL1Events, preEntriesOf } from "../core/events/derive";
import type { EventsBatch, L1Row } from "../core/events/derive";
import { provenanceSpans } from "../core/attribution/marks";
import { plainAnchors } from "../core/schema/doc";
import { StorageError } from "../storage/port";
import type { ChangeMeta, ProjectedText, Storage, WriteAck } from "../storage/port";
import type { StorageEvent } from "../app/status";
import { paraField } from "./paraField";
import type { LocalChange } from "./session";

export interface ChangeDescription {
  bytes: Uint8Array;
  meta: ChangeMeta;
}

/**
 * The paragraphs whose TEXT this change changed, with the text each holds now (D1: `0008_node_text`).
 *
 * Only what changed: a keystroke in one paragraph sends that paragraph, not the document. A change that touched no text
 * (an anchor write, a settings write) sends nothing — the projection is restamped at the new frontier either way, so
 * `is_current` stays true and the row's text is never rewritten for no reason. A deleted paragraph sends nothing: its
 * row keeps the last text, and `nodes.end_kind` is the authority on whether it is alive.
 */
export function projectedTexts(c: LocalChange): ProjectedText[] {
  const tr = c.tr;
  const plan = tr?.state.field(paraField, false)?.plan ?? null;
  const beforeText = tr ? tr.startState.doc.toString() : (c.before.body ?? "");
  const beforeParas = tr ? (tr.startState.field(paraField, false)?.paras ?? preEntriesOf(c.before)) : preEntriesOf(c.before);
  const afterText = tr && plan ? tr.newDoc.toString() : c.after.body;
  const afterParas = tr && plan ? plan.paras : paraEntriesOf(c.after);
  const before = new Map(beforeParas.map((p) => [p.id, beforeText.slice(p.start, p.end)]));
  // The marks are in `after` coordinates, the same space as the paragraph offsets below.
  const spans = provenanceSpans(c.after);
  const out: ProjectedText[] = [];
  for (const p of afterParas) {
    const text = afterText.slice(p.start, p.end);
    if (before.get(p.id) === text) continue;
    let ai = 0;
    let modified = 0;
    for (const s of spans) {
      const from = Math.max(s.start, p.start);
      const to = Math.min(s.end, p.end);
      if (to > from) {
        if (s.modified) modified += to - from;
        else ai += to - from;
      }
    }
    out.push({
      nodeId: p.id,
      text,
      attribution: { human_chars: p.end - p.start - ai - modified, ai_chars: ai, modified_chars: modified },
    });
  }
  return out;
}

/** The change's bytes and the metadata Rust stores beside them, read from the document after the change landed. */
export function describeChange(c: LocalChange, nowMs: number): ChangeDescription {
  const bytes = A.getLastLocalChange(c.after);
  if (!bytes) throw new Error("no local change to describe");
  const m = A.decodeChange(bytes);
  // `decodeChange` does NOT carry the 3.5 `author` field (measured: its keys are ops, actor, hash, seq, startOp, time,
  // message, deps). The author lives in the change METADATA, so read it there: the changes since `before`'s heads are
  // this change (and nothing else), found by hash. Without this every stored change had `author = NULL`, and the
  // proposal store (which refuses an acceptance not authored by the human key) could never record one.
  const author = A.getChangesMetaSince(c.after, A.getHeads(c.before)).find((x) => x.hash === m.hash)?.author ?? null;
  return {
    bytes,
    meta: {
      doc_id: c.after.doc_id.toString(),
      hash: m.hash,
      actor: m.actor,
      seq: m.seq,
      author,
      am_time_s: m.time,
      deps: [...m.deps],
      ingested_ms: nowMs,
      heads: [...A.getHeads(c.after)],
      texts: projectedTexts(c),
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
  return e.code === "model" || e.code === "refused" ? "invalid" : e.code;
};

/** Tell the badge what happened; resolves true when the write was acknowledged, false when it failed. Never rejects. */
function watch(p: Promise<WriteAck>, deps: PersistDeps): Promise<boolean> {
  return p.then(
    (ack) => {
      deps.onEvent({ type: "ack", ack });
      return true;
    },
    (e: unknown) => {
      deps.onEvent({ type: "error", code: codeOf(e), message: messageOf(e) });
      return false;
    },
  );
}

/**
 * Persist one local change (see the header: the writes are CALLED synchronously, in order).
 *
 * Returns a promise for callers that must not proceed until the change is stored (Phase 4: a proposal's resolution names
 * the change, and the store refuses a change it has not seen). It resolves `true` once the change AND its events were
 * acknowledged, `false` if anything failed, and never rejects. The editor ignores it: typing never waits on this.
 */
export function persistChange(c: LocalChange, deps: PersistDeps): Promise<boolean> {
  let desc: ChangeDescription;
  try {
    desc = describeChange(c, deps.now());
  } catch (e) {
    deps.onEvent({ type: "error", code: "invalid", message: messageOf(e) });
    return Promise.resolve(false);
  }
  // 1. The bytes first. If this throws synchronously the adapter is broken and nothing was written.
  let write: Promise<WriteAck>;
  try {
    write = deps.storage.appendChanges(desc.bytes, desc.meta);
  } catch (e) {
    deps.onEvent({ type: "error", code: "invalid", message: messageOf(e) });
    return Promise.resolve(false);
  }
  const changeDone = watch(write, deps);

  // 2. The derived rows, still synchronously.
  let batch: EventsBatch;
  try {
    batch = deriveEvents(c, deps);
  } catch (e) {
    deps.onEvent({ type: "error", code: "invalid", message: messageOf(e) });
    return changeDone.then(() => false);
  }
  deps.onRecordedStep?.(desc.bytes, batch.rows);
  if (batch.rows.length === 0 && batch.births.length === 0 && batch.ends.length === 0) return changeDone;
  try {
    const eventsDone = watch(deps.storage.appendEvents(batch), deps);
    return Promise.all([changeDone, eventsDone]).then(([a, b]) => a && b);
  } catch (e) {
    deps.onEvent({ type: "error", code: "invalid", message: messageOf(e) });
    return changeDone.then(() => false);
  }
}
