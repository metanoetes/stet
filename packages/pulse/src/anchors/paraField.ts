// The live paragraph -> node_id map, as a CM6 StateField (PROPOSAL §3: "CM6: is a decoration enough? No").
//
// The field is the VIEW-side copy of paragraph identity. The durable truth is `doc.anchors`; the fuzz test asserts
// the two agree. The field is advanced by each transaction's ChangeSet through the pure planner, so the same
// transition that picks the new ids also yields the anchor writes (`plan.ops`) that cmBinding's `onChange` then
// performs inside the SAME Automerge change as the text splice. The ids are therefore decided once, in one place.
//
// Remote transactions (annotated `fromAutomerge`) only move positions; they never mint. `session.reconcile()`
// follows every pull with a `setParas` effect resolved from the document's own anchors.
import { Facet, StateEffect, StateField } from "@codemirror/state";
import type { Extension } from "@codemirror/state";
import { fromAutomerge } from "../automerge/cmBinding";
import { mintNodeId } from "../automerge/doc";
import type { NodeId } from "../automerge/doc";
import { classifyTransition } from "./classify";
import type { Edit } from "./classify";
import { LastCutRegister } from "./lastCut";
import { planTransition } from "./plan";
import type { ParaEntry, Plan } from "./plan";

export interface ParaConfig {
  /** CSPRNG ids in production; seeded in tests. */
  mint: () => NodeId;
  now: () => number;
  register: LastCutRegister;
}

export interface ParaState {
  paras: readonly ParaEntry[];
  /** The plan the LAST local transaction produced; consumed by `onChange` in the same turn. Null otherwise. */
  plan: Plan | null;
}

const FALLBACK: ParaConfig = { mint: mintNodeId, now: () => Date.now(), register: new LastCutRegister() };

export const paraConfig = Facet.define<ParaConfig, ParaConfig>({ combine: (v) => v[0] ?? FALLBACK });

/** Replace the map wholesale (after load or a remote merge). The entries must describe the CURRENT document. */
export const setParas = StateEffect.define<readonly ParaEntry[]>();

export const paraField = StateField.define<ParaState>({
  create: () => ({ paras: [], plan: null }),
  update(v, tr) {
    for (const e of tr.effects) if (e.is(setParas)) return { paras: e.value, plan: null };
    if (!tr.docChanged) return v.plan ? { paras: v.paras, plan: null } : v;

    const edits: Edit[] = [];
    tr.changes.iterChanges((fromA, toA, fromB, toB) => edits.push({ fromA, toA, fromB, toB }));
    const pre = { text: tr.startState.doc.toString(), paras: v.paras };
    const post = { text: tr.newDoc.toString() };

    if (tr.annotation(fromAutomerge)) {
      const t = classifyTransition(pre, post, edits);
      const paras: ParaEntry[] = [];
      t.blocks.forEach((b, j) => {
        const id = t.owners[j];
        if (id) paras.push({ id, start: b.start, end: b.end, witness: t.witness[j]! });
      });
      return { paras, plan: null };
    }

    const cfg = tr.startState.facet(paraConfig);
    const plan = planTransition(pre, post, edits, {
      mint: cfg.mint,
      paste: tr.isUserEvent("input.paste"),
      cut: tr.isUserEvent("delete.cut"),
      register: cfg.register,
      now: cfg.now(),
    });
    return { paras: plan.paras, plan };
  },
});

export function paraExtensions(cfg: Partial<ParaConfig> = {}): Extension {
  return [paraField, paraConfig.of({ ...FALLBACK, register: new LastCutRegister(), ...cfg })];
}
