// StetDoc: the Automerge document schema (PROPOSAL §3).
//
// Automerge 3.x rule: every plain JS string in a doc is collaborative TEXT. Ids, enums and cursors are
// therefore ImmutableString (an LWW scalar); a plain string there would merge character by character.
// `body` is the only collaborative text.
import * as A from "@automerge/automerge/slim";

export type NodeId = `n_${string}`;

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

/** A new doc, built in exactly one change. `author` stamps every change this handle makes. */
export function initDoc(docId: string, opts: { author?: string } = {}): A.Doc<StetDoc> {
  const d = A.init<StetDoc>(opts.author === undefined ? {} : { author: opts.author });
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
