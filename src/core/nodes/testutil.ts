// Test-only helpers for the pure node tests: build a paragraph map and apply edits with no CodeMirror.
import type { NodeId } from "../schema/doc";
import { classifyTransition } from "./classify";
import type { Edit, PreEntry, PreState, Transition } from "./classify";
import { LastCutRegister } from "./lastCut";
import { nodeRows } from "./lineage";
import type { AnchorRecord, NodeRow } from "./lineage";
import { planTransition } from "./plan";
import type { Plan } from "./plan";
import { firstInk, splitParagraphs } from "./split";

export const nid = (s: string) => `n_${s.padEnd(12, "0")}` as NodeId;

/** Ids n_a…, n_b…, in document order; witness = first ink of the block (what a fresh document has). */
export function preOf(text: string, ids?: string[]): PreState {
  const paras: PreEntry[] = splitParagraphs(text).map((b, i) => ({
    id: nid(ids?.[i] ?? String.fromCharCode(97 + i)),
    start: b.start,
    end: b.end,
    witness: firstInk(text, b.start, b.end),
  }));
  return { text, paras };
}

export interface Ed {
  from: number;
  to?: number;
  insert?: string;
}

/** Apply ascending, non-overlapping edits (positions in the PRE text); return the post text and the ChangeSet-shaped ranges. */
export function apply(text: string, eds: Ed[]): { post: string; edits: Edit[] } {
  let post = "";
  let cur = 0;
  let delta = 0;
  const edits: Edit[] = [];
  for (const e of eds) {
    const to = e.to ?? e.from;
    const ins = e.insert ?? "";
    post += text.slice(cur, e.from) + ins;
    edits.push({ fromA: e.from, toA: to, fromB: e.from + delta, toB: e.from + delta + ins.length });
    delta += ins.length - (to - e.from);
    cur = to;
  }
  return { post: post + text.slice(cur), edits };
}

export function classify(text: string, eds: Ed[], ids?: string[]): { pre: PreState; post: string; t: Transition } {
  const pre = preOf(text, ids);
  const { post, edits } = apply(text, eds);
  return { pre, post, t: classifyTransition(pre, { text: post }, edits) };
}

/** `kind:id` per pre-edit paragraph, e.g. ["kept:a", "merged:b>a"], for compact assertions. */
export const summary = (t: Transition): string[] =>
  t.verdicts.map((v) => `${v.kind}:${v.id.slice(2, 3)}${v.kind === "merged" ? ">" + v.into.slice(2, 3) : ""}`);

// ---------------------------------------------------------------------------------------------------------------------
// Shared by src/editor/lineage.test.ts (jsdom, in-memory rows) and src/core/nodes/lineage-db.test.ts (node, real SQLite).
// Neither file may import the other, and the jsdom one may import nothing from Node: these helpers are plain TypeScript.

/** A node row as the deriver holds it: `NodeRow` plus the L1 transaction ids of its birth and end. */
export interface LedgerRow extends NodeRow {
  born_tx: number;
  end_tx: number | null;
}

/**
 * The bookkeeping the Layer 1 deriver (S5) does: given the current anchors as `NodeRow`s and a transaction id, report
 * which nodes are NEW (to INSERT, parents before children) and which just ENDED (to UPDATE). Remembers what it has seen.
 */
export class NodeLedger {
  private readonly seen = new Map<NodeId, LedgerRow>();

  step(rows: readonly NodeRow[], tx: number): { inserts: LedgerRow[]; ends: LedgerRow[] } {
    const inserts: LedgerRow[] = [];
    const ends: LedgerRow[] = [];
    const fresh = rows.filter((r) => !this.seen.has(r.node_id));
    // parents first: a batch may hold a child whose parent is also new (nodeRows itself sorts by id, not by dependency)
    while (fresh.length > 0) {
      const i = fresh.findIndex((r) => !r.parent_id || !fresh.some((f) => f.node_id === r.parent_id));
      const r = fresh.splice(i < 0 ? 0 : i, 1)[0]!;
      // born live: the end, if it already has one, is reported by the loop below, as the UPDATE the deriver would run
      const row: LedgerRow = { ...r, end_kind: null, merged_into: null, born_tx: tx, end_tx: null };
      this.seen.set(r.node_id, row);
      inserts.push({ ...row });
    }
    for (const r of rows) {
      const row = this.seen.get(r.node_id)!;
      if (r.end_kind && row.end_kind === null) {
        row.end_kind = r.end_kind;
        row.merged_into = r.merged_into;
        row.end_tx = tx;
        ends.push({ ...row });
      }
    }
    return { inserts, ends };
  }

  row(id: string): LedgerRow | undefined {
    return this.seen.get(id as NodeId);
  }

  rows(): LedgerRow[] {
    return [...this.seen.values()].sort((a, b) => (a.node_id < b.node_id ? -1 : 1));
  }
}

/**
 * A document edited through the PURE planner only (no CodeMirror, no Automerge): the same `planTransition` the editor
 * runs, with its `ops` applied to a plain anchor map. This is what lets the schema-acceptance test run in Node.
 */
export class PureEditor {
  text: string;
  paras: PreEntry[];
  readonly anchors: Record<string, AnchorRecord> = {};
  readonly register = new LastCutRegister();
  private n = 0;
  now = 0;
  /** Every plan returned so far, in order. */
  readonly plans: Plan[] = [];

  constructor(text: string, ids?: string[]) {
    this.text = text;
    this.paras = preOf(text, ids).paras.map((p) => ({ ...p }));
    for (const p of this.paras) this.anchors[p.id] = { born: "init" };
  }

  ids(): NodeId[] {
    return this.paras.map((p) => p.id);
  }

  textOf(id: string): string {
    const p = this.paras.find((q) => q.id === id)!;
    return this.text.slice(p.start, p.end);
  }

  edit(eds: Ed[], opts: { paste?: boolean; cut?: boolean } = {}): Plan {
    const { post, edits } = apply(this.text, eds);
    const plan = planTransition({ text: this.text, paras: this.paras }, { text: post }, edits, {
      mint: () => nid(`m${this.n++}`),
      paste: opts.paste ?? false,
      cut: opts.cut ?? false,
      register: this.register,
      now: this.now,
    });
    for (const op of plan.ops) {
      if (op.op === "born") this.anchors[op.id] = op.parent ? { born: op.born, parent: op.parent } : { born: op.born };
      else if (op.op === "end") {
        const a = this.anchors[op.id]!;
        if (!a.end) a.end = op.kind === "merged" ? { kind: "merged", into: op.into } : { kind: "deleted" };
      }
    }
    if (plan.cutRecord) this.register.record(plan.cutRecord.text, plan.cutRecord.nodeId, this.now);
    if (plan.ops.some((o) => o.op === "born" && o.born === "move")) this.register.clear();
    this.text = post;
    this.paras = plan.paras.map((p) => ({ ...p }));
    this.plans.push(plan);
    return plan;
  }

  rows(): NodeRow[] {
    return nodeRows(this.anchors);
  }
}
