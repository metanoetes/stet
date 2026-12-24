// StetDoc: the Automerge document schema (SPEC §3.2 / PROPOSAL §3).
//
// Automerge 3.x rule: every plain JS string in a doc is collaborative TEXT. Ids, enums and cursors are
// therefore ImmutableString (an LWW scalar); a plain string there would merge character by character.
// `body` is the only collaborative text.
//
// The node id is carried twice: as the `anchors` map key (how the map is addressed) and as `Anchor.id`,
// an ImmutableString value. The latter is what proves an id survives a merge as an LWW scalar and not as
// text; `parent` / `end.into` are node ids stored the same way. The readers live here; `../anchors/write`
// is the only writer of the anchor record.
import * as A from "@automerge/automerge/slim";
import type { AnchorRecord, EndKind } from "../anchors/lineage";
import type { Witness } from "../anchors/resolve";
import { splitParagraphs } from "../anchors/split";

export type NodeId = `n_${string}`;

export const BODY: A.Prop[] = ["body"];

export interface Anchor {
  /** The node id itself, as an LWW ImmutableString (round-trips save/load and merge as a value). */
  id: A.ImmutableString;
  /** Automerge cursor string: a "witness" character inside the paragraph. */
  at: A.ImmutableString;
  /** 'init' | 'split' | 'paste' | 'move' | 'repair' */
  born: A.ImmutableString;
  /** NodeId split-from / moved-from. */
  parent?: A.ImmutableString;
  /** Set once by the actor whose change killed it: kind 'deleted' | 'merged' (+ `into` for merged). */
  end?: { kind: A.ImmutableString; into?: A.ImmutableString };
}

export interface StetDoc {
  /** "stet/1" */
  schema: A.ImmutableString;
  /** Same 32-hex as SQLite docs.doc_id. */
  doc_id: A.ImmutableString;
  /** The markdown source. The ONLY collaborative text field. */
  body: string;
  anchors: { [id: NodeId]: Anchor };
}

export const SCHEMA_VERSION = "stet/1";

/** A new doc, built in exactly one change. `author` stamps every change this handle makes; `actor` fixes the
 *  Automerge actor id (tests only: production lets Automerge pick a random one per session, S3 note). */
export function initDoc(docId: string, opts: { author?: string; actor?: string } = {}): A.Doc<StetDoc> {
  const initOpts = { ...(opts.author !== undefined ? { author: opts.author } : {}), ...(opts.actor !== undefined ? { actor: opts.actor } : {}) };
  const d = A.init<StetDoc>(initOpts);
  return A.change(d, (x) => {
    x.schema = new A.ImmutableString(SCHEMA_VERSION);
    x.doc_id = new A.ImmutableString(docId);
    x.body = "";
    x.anchors = {};
  });
}

/** Load a saved document (`A.save` output) with the same StetDoc shape and optional author/actor options. */
export function loadDoc(bytes: Uint8Array, opts: { author?: string; actor?: string } = {}): A.Doc<StetDoc> {
  const initOpts = { ...(opts.author !== undefined ? { author: opts.author } : {}), ...(opts.actor !== undefined ? { actor: opts.actor } : {}) };
  return A.load<StetDoc>(bytes, initOpts);
}

/** Serialize an Automerge StetDoc into its compact binary representation (`A.save`). */
export function saveDoc(doc: A.Doc<StetDoc>): Uint8Array {
  return A.save(doc);
}

/** Return the current Automerge DAG heads (`A.getHeads`) as 64-hex change hashes. */
export function getDocHeads(doc: A.Doc<StetDoc>): string[] {
  return [...A.getHeads(doc)];
}

const B32 = "abcdefghijklmnopqrstuvwxyz234567";

/** `len` lowercase base32 characters from the platform CSPRNG (32 symbols: `byte & 31` is unbiased). */
export function randomBase32(len: number): string {
  // Global `crypto` exists in browsers, the Tauri webview and Node >= 19, so no node:crypto fallback is needed.
  const bytes = globalThis.crypto.getRandomValues(new Uint8Array(len));
  let out = "";
  for (const b of bytes) out += B32[b & 31];
  return out;
}

/** `n_` + 12 base32 chars = 60 bits. Fits SQLite's `nodes.node_id` CHECK (length 14, GLOB 'n_[0-9a-z]*'). */
export function mintNodeId(): NodeId {
  return `n_${randomBase32(12)}`;
}

/** `doc.anchors` as plain records (ImmutableStrings unwrapped), the input of `nodeRows`. Safe on an uninitialised `A.init()` doc. */
export function plainAnchors(doc: A.Doc<StetDoc>): Record<string, AnchorRecord> {
  const out: Record<string, AnchorRecord> = {};
  if (!doc.anchors) return out;
  for (const [id, a] of Object.entries(doc.anchors)) {
    const rec: AnchorRecord = { born: a.born.toString() };
    if (a.parent) rec.parent = a.parent.toString() as NodeId;
    if (a.end) {
      rec.end = { kind: a.end.kind.toString() as EndKind };
      if (a.end.into) rec.end.into = a.end.into.toString() as NodeId;
    }
    out[id] = rec;
  }
  return out;
}

/** Live anchors (no `end`) with their cursors resolved to indexes, and whether each cursor's own character still exists. */
export function readWitnesses(doc: A.Doc<StetDoc>): Witness[] {
  if (typeof doc.body !== "string" || !doc.anchors) return [];
  const len = doc.body.length;
  const out: Witness[] = [];
  for (const [id, a] of Object.entries(doc.anchors)) {
    if (a.end) continue;
    const cursor = a.at.toString();
    const pos = A.getCursorPosition(doc, BODY, cursor);
    // A cursor string is the op id of its character. If the character at `pos` has a different op id, the witness
    // character was deleted and `pos` is merely where the deletion point resolved.
    const alive = pos < len && A.getCursor(doc, BODY, pos) === cursor;
    out.push({ id: id as NodeId, pos, alive });
  }
  return out;
}

export interface DocHistoryFrame {
  hash: string;
  seq: number;
  timeSec: number;
  body: string;
}

export interface DeletedAnchorPassage {
  nodeId: NodeId;
  text: string;
  hash: string;
  seq: number;
}

/**
 * Sample distinct historical `body` states from the Automerge CRDT DAG (`A.getChangesMetaSince` + `A.view`).
 * Consecutive anchor-only changes with identical `body` are collapsed; up to `maxFrames` states are returned
 * in chronological order, always preserving the earliest non-empty state and the latest head state.
 */
export function readDocHistoryFrames(doc: A.Doc<StetDoc>, maxFrames = 64): DocHistoryFrame[] {
  const metas = A.getChangesMetaSince(doc, []);
  if (!metas || metas.length === 0) return [];
  const distinct: DocHistoryFrame[] = [];
  for (const m of metas) {
    const snap = A.view(doc, [m.hash]);
    const body = typeof snap.body === "string" ? snap.body : "";
    const prev = distinct[distinct.length - 1];
    if (prev && prev.body === body) {
      prev.hash = m.hash;
      prev.seq = m.seq;
      prev.timeSec = m.time;
      continue;
    }
    distinct.push({ hash: m.hash, seq: m.seq, timeSec: m.time, body });
  }
  const nonEmpty = distinct.length > 1 && distinct[0]!.body === "" ? distinct.slice(1) : distinct;
  if (nonEmpty.length <= maxFrames || maxFrames < 3) return nonEmpty;
  const sampled: DocHistoryFrame[] = [nonEmpty[0]!];
  const interior = maxFrames - 2;
  const span = nonEmpty.length - 2;
  for (let i = 1; i <= interior; i++) {
    const idx = Math.min(nonEmpty.length - 2, Math.max(1, Math.round((i * span) / (interior + 1))));
    if (sampled[sampled.length - 1]!.hash !== nonEmpty[idx]!.hash) {
      sampled.push(nonEmpty[idx]!);
    }
  }
  const last = nonEmpty[nonEmpty.length - 1]!;
  if (sampled[sampled.length - 1]!.hash !== last.hash) sampled.push(last);
  return sampled;
}

/**
 * Recover the final pre-deletion text of paragraphs whose Automerge anchor ended with `kind === 'deleted'`
 * (excluding paragraphs that were merely moved into a currently-live `born === 'move'` descendant or whose
 * text is still present in `doc.body`).
 */
export function readDeletedAnchorPassages(doc: A.Doc<StetDoc>, maxItems = 24): DeletedAnchorPassage[] {
  if (!doc.anchors) return [];
  const liveMovedOrigins = new Set<string>();
  const walkMoveAncestors = (startId: string) => {
    let cur: string | undefined = startId;
    const guard = new Set<string>();
    while (cur && !guard.has(cur)) {
      guard.add(cur);
      const a: Anchor | undefined = doc.anchors[cur as NodeId];
      if (!a || a.born.toString() !== "move" || !a.parent) break;
      const p: string = a.parent.toString();
      liveMovedOrigins.add(p);
      cur = p;
    }
  };
  for (const [id, a] of Object.entries(doc.anchors)) {
    if (!a.end) walkMoveAncestors(id);
  }

  const deletedIds: NodeId[] = [];
  for (const [id, a] of Object.entries(doc.anchors)) {
    if (a.end && a.end.kind.toString() === "deleted" && !liveMovedOrigins.has(id)) {
      deletedIds.push(id as NodeId);
    }
  }
  if (deletedIds.length === 0) return [];

  const metas = A.getChangesMetaSince(doc, []);
  const latestByNode = new Map<NodeId, DeletedAnchorPassage>();
  for (const m of metas) {
    const snap = A.view(doc, [m.hash]);
    if (typeof snap.body !== "string" || !snap.anchors || snap.body.trim() === "") continue;
    let blocksCache: ReturnType<typeof splitParagraphs> | null = null;
    for (const id of deletedIds) {
      const a = snap.anchors[id];
      if (!a || a.end) continue;
      const pos = A.getCursorPosition(snap, BODY, a.at.toString());
      if (!blocksCache) blocksCache = splitParagraphs(snap.body);
      const blk = blocksCache.find((b) => pos >= b.start && pos <= b.end);
      if (blk && blk.text.trim().length >= 4) {
        latestByNode.set(id, {
          nodeId: id,
          text: blk.text.trim(),
          hash: m.hash,
          seq: m.seq,
        });
      }
    }
  }

  const currentBody = typeof doc.body === "string" ? doc.body : "";
  const seenTexts = new Set<string>();
  const out: DeletedAnchorPassage[] = [];
  for (const item of [...latestByNode.values()].sort((a, b) => b.seq - a.seq)) {
    if (currentBody.includes(item.text) || seenTexts.has(item.text)) continue;
    seenTexts.add(item.text);
    out.push(item);
    if (out.length >= maxItems) break;
  }
  return out;
}
