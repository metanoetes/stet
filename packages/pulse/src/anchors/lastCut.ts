// The in-process "last cut" register (decision #11). Pure: `now` is a parameter.
//
// Cut-and-paste identity is tracked here, not through clipboard MIME types (WKWebView custom MIME support is
// unverified). A paste whose text matches the last cut within TTL becomes `born = 'move', parent = <cut node>`;
// any other paste is a fresh node. A paste from another app can never match, so it is a new node (accepted).
import type { NodeId } from "../automerge/doc";

export const CUT_TTL_MS = 30_000;

export interface CutRecord {
  hash: string;
  nodeId: NodeId;
  atMs: number;
}

/** Whitespace-insensitive at the edges: a cut of "text\n" pastes back as "text". */
export const normalizeForCut = (s: string): string => s.replace(/\r\n/g, "\n").trim();

/** cyrb53: a fast non-cryptographic 53-bit hash. Deterministic, so the register is testable without a clock or crypto. */
export function hashText(s: string): string {
  let h1 = 0xdeadbeef;
  let h2 = 0x41c6ce57;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    h1 = Math.imul(h1 ^ c, 2654435761);
    h2 = Math.imul(h2 ^ c, 1597334677);
  }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507) ^ Math.imul(h2 ^ (h2 >>> 13), 3266489909);
  h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507) ^ Math.imul(h1 ^ (h1 >>> 13), 3266489909);
  return `${(4294967296 * (2097151 & h2) + (h1 >>> 0)).toString(36)}:${s.length}`;
}

export type PasteBirth = { born: "move"; parent: NodeId } | { born: "paste" };

/** Holds at most one cut (the LAST one). Consumed by the first matching paste. */
export class LastCutRegister {
  private rec: CutRecord | null = null;

  record(text: string, nodeId: NodeId, now: number): void {
    const t = normalizeForCut(text);
    this.rec = t === "" ? null : { hash: hashText(t), nodeId, atMs: now };
  }

  /** Read-only: what would a paste of `text` be at `now`? A plan can call this without side effects. */
  peek(text: string, now: number): PasteBirth {
    const r = this.rec;
    if (r && now - r.atMs <= CUT_TTL_MS && r.hash === hashText(normalizeForCut(text))) return { born: "move", parent: r.nodeId };
    return { born: "paste" };
  }

  /** Marks a matched cut as used: pasting the same text a second time is a copy, not another move. */
  consume(text: string, now: number): PasteBirth {
    const b = this.peek(text, now);
    if (b.born === "move") this.rec = null;
    return b;
  }

  /** Drop the record (the editor calls this once a `move` has been minted from it). */
  clear(): void {
    this.rec = null;
  }

  get current(): CutRecord | null {
    return this.rec;
  }
}
