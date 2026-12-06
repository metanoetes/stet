// Pure Automerge replay log for the timeline scrubber (Phase 2).
//
// No DOM, no Tauri, no network, no wall clock, and NO second document store:
// - Holds the exact Automerge `snapshot` + `changes` bytes from `Storage.loadDoc` (plus incremental local changes)
//   and a lightweight `L1TimelinePoint[]` index mapping each 1-based `txId` to its `changeIndex`.
// - Reconstructs the document at any `txId` on demand by replaying `changes.slice(0, changeIndex + 1)` onto `snapshot`.
// - Never re-implements Layer 2 burst chunking: L2 bursts come solely from Rust (`Storage.l2Bursts`), and selecting
//   a burst scrubs to `burst.txLast` through this exact same `replayDocAtTx` function.
import * as A from "@automerge/automerge/slim";
import type { NodeId, StetDoc } from "../schema/doc";
import { HEX64 } from "./derive";
import type { L1Row, OpType } from "./derive";
import { rebuildEvents, replayChange } from "./rebuild";

/** Fallback 64-hex placeholder used only when deriving L1 points from an author-less browser scratchpad change. */
const EPHEMERAL_REPLAY_PUBKEY = "0".repeat(64);

export interface L1TimelinePoint {
  readonly txId: number;
  readonly changeIndex: number;
  readonly nodeId: NodeId;
  readonly opType: OpType;
  readonly charsIns: number;
  readonly charsDel: number;
}

export interface ReplayLog {
  readonly snapshot: Uint8Array | null;
  readonly changes: readonly Uint8Array[];
  readonly points: readonly L1TimelinePoint[];
}

export function emptyReplayLog(): ReplayLog {
  return { snapshot: null, changes: [], points: [] };
}

function resolveActorForReplay(changeBytes: Uint8Array, fallbackPubkey?: string | null): string {
  const decoded = A.decodeChange(changeBytes);
  if (decoded.author && HEX64.test(decoded.author)) return decoded.author;
  if (fallbackPubkey && HEX64.test(fallbackPubkey)) return fallbackPubkey;
  return EPHEMERAL_REPLAY_PUBKEY;
}

/** Build a `ReplayLog` from stored `loadDoc` bytes (`snapshot` + `changes` in ingest order). */
export function buildReplayLog(
  snapshot: Uint8Array | null,
  changes: readonly Uint8Array[],
  fallbackPubkey?: string | null,
): ReplayLog {
  let doc = snapshot ? A.load<StetDoc>(snapshot) : A.init<StetDoc>();
  const points: L1TimelinePoint[] = [];

  changes.forEach((bytes, changeIndex) => {
    const step = replayChange(doc, bytes);
    const actorPubkey = resolveActorForReplay(bytes, fallbackPubkey);
    const batch = rebuildEvents(step, { actorPubkey, tMs: 0 });
    for (const r of batch.rows) {
      points.push({
        txId: points.length + 1,
        changeIndex,
        nodeId: r.node_id,
        opType: r.op_type,
        charsIns: r.chars_ins,
        charsDel: r.chars_del,
      });
    }
    doc = step.after;
  });

  return { snapshot, changes: [...changes], points };
}

/** Append one live local Automerge change and its derived L1 rows in O(rows) without replaying earlier history. */
export function appendReplayStep(
  log: ReplayLog,
  changeBytes: Uint8Array,
  rows: readonly Pick<L1Row, "node_id" | "op_type" | "chars_ins" | "chars_del">[],
): ReplayLog {
  const changeIndex = log.changes.length;
  const nextChanges = [...log.changes, changeBytes];
  if (rows.length === 0) {
    return { snapshot: log.snapshot, changes: nextChanges, points: log.points };
  }
  let nextTx = log.points.length > 0 ? log.points[log.points.length - 1]!.txId : 0;
  const added: L1TimelinePoint[] = rows.map((r) => {
    nextTx += 1;
    return {
      txId: nextTx,
      changeIndex,
      nodeId: r.node_id,
      opType: r.op_type,
      charsIns: r.chars_ins,
      charsDel: r.chars_del,
    };
  });
  return { snapshot: log.snapshot, changes: nextChanges, points: [...log.points, ...added] };
}

/**
 * Reconstruct the Automerge document at `txId` from `log.snapshot` and `log.changes` up to that transaction.
 * Does not mutate any live document.
 */
export function replayDocAtTx(log: ReplayLog, txId: number): A.Doc<StetDoc> {
  const base = log.snapshot ? A.load<StetDoc>(log.snapshot) : A.init<StetDoc>();
  if (txId <= 0 || log.points.length === 0) return base;

  let target: L1TimelinePoint | null = null;
  for (let i = log.points.length - 1; i >= 0; i--) {
    const p = log.points[i]!;
    if (p.txId <= txId) {
      target = p;
      break;
    }
  }
  if (!target) return base;

  const prefix = log.changes.slice(0, target.changeIndex + 1);
  if (prefix.length === 0) return base;
  const [replayed] = A.applyChanges(base, [...prefix]);
  return replayed;
}
