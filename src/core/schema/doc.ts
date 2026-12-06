// StetDoc: the Automerge document schema (PROPOSAL §3).
//
// Automerge 3.x rule: every plain JS string in a doc is collaborative TEXT. Ids, enums and cursors are
// therefore ImmutableString (an LWW scalar); a plain string there would merge character by character.
// `body` is the only collaborative text.
//
// S5: this is also where the two readers of `doc.anchors` live (`plainAnchors`, `readWitnesses`), because
// `core/events` (the Layer 1 deriver) needs them and `core/**` must not import from `editor/**`.
// `src/editor/anchors.ts` re-exports them; the writer (`writeOps`) stays there.
import * as A from "@automerge/automerge/slim";
import type { AnchorRecord, EndKind } from "../nodes/lineage";
import type { Witness } from "../nodes/resolve";

export type NodeId = `n_${string}`;

const BODY: A.Prop[] = ["body"];

export interface Anchor {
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
