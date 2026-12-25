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

/** Holds the last cut (either a single cut span or an ordered multi-block cut). Consumed by matching paste. */
export class LastCutRegister {
  private rec: CutRecord | null = null;
  private multiRecs: CutRecord[] = [];

  record(text: string, nodeId: NodeId, now: number): void {
    const t = normalizeForCut(text);
    this.rec = t === "" ? null : { hash: hashText(t), nodeId, atMs: now };
    this.multiRecs = [];
  }

  /** Record a multi-paragraph cut so pasting all (or any subset) of the cut blocks preserves `born = 'move'`. */
  recordBlocks(blocks: readonly { text: string; nodeId: NodeId }[], now: number): void {
    const next: CutRecord[] = [];
    for (const b of blocks) {
      const t = normalizeForCut(b.text);
      if (t !== "") next.push({ hash: hashText(t), nodeId: b.nodeId, atMs: now });
    }
    if (next.length === 1) {
      this.rec = next[0]!;
      this.multiRecs = [];
    } else {
      this.rec = next[0] ?? null;
      this.multiRecs = next;
    }
  }

  /** Read-only: what would a paste of `text` be at `now`? Optional `claimed` tracks already-matched multi-cut ids in one plan. */
  peek(text: string, now: number, claimed?: ReadonlySet<NodeId>): PasteBirth {
    const h = hashText(normalizeForCut(text));
    if (this.multiRecs.length > 0) {
      for (const r of this.multiRecs) {
        if (now - r.atMs <= CUT_TTL_MS && r.hash === h && (!claimed || !claimed.has(r.nodeId))) {
          return { born: "move", parent: r.nodeId };
        }
      }
      return { born: "paste" };
    }
    const r = this.rec;
    if (r && now - r.atMs <= CUT_TTL_MS && r.hash === h && (!claimed || !claimed.has(r.nodeId))) {
      return { born: "move", parent: r.nodeId };
    }
    return { born: "paste" };
  }

  /** Marks a matched cut as used: pasting the same text a second time is a copy, not another move. */
  consume(text: string, now: number): PasteBirth;
  /** Removes a single matched cut entry by its origin node id (preserving other blocks of a multi-block cut). */
  consume(nodeId: NodeId): boolean;
  consume(textOrNodeId: string | NodeId, now?: number): PasteBirth | boolean {
    if (now === undefined) {
      return this.consumeNodeId(textOrNodeId as NodeId);
    }
    const b = this.peek(textOrNodeId, now);
    if (b.born === "move") {
      this.consumeNodeId(b.parent);
    }
    return b;
  }

  private consumeNodeId(nodeId: NodeId): boolean {
    if (this.multiRecs.length > 0) {
      const idx = this.multiRecs.findIndex((r) => r.nodeId === nodeId);
      if (idx < 0) return false;
      this.multiRecs.splice(idx, 1);
      this.rec = this.multiRecs[0] ?? null;
      return true;
    }
    if (this.rec && this.rec.nodeId === nodeId) {
      this.rec = null;
      return true;
    }
    return false;
  }

  /** Drop the record (the editor calls this once a `move` has been minted from it). */
  clear(): void {
    this.rec = null;
    this.multiRecs = [];
  }

  get current(): CutRecord | null {
    return this.rec;
  }

  get currentBlocks(): readonly CutRecord[] {
    return this.multiRecs.length > 0 ? this.multiRecs : this.rec ? [this.rec] : [];
  }
}
