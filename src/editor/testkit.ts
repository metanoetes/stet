// Test-only: a heads-off editor peer (EditorState + the same session wiring as the real view), seeded ids, a PRNG.
// The integration test uses a real EditorView; the fuzz uses these so 1000 operations stay fast.
import { EditorState } from "@codemirror/state";
import type { TransactionSpec } from "@codemirror/state";
import { Sync } from "../automerge/cmBinding";
import type { CmPort, DocRef } from "../automerge/cmBinding";
import type { NodeId } from "../core/schema/doc";
import { paraExtensions } from "./paraField";
import type { ParaConfig } from "./paraField";
import { createSession } from "./session";
import type { Session } from "./session";

const B32 = "abcdefghijklmnopqrstuvwxyz234567";

export function rng(seed: number) {
  let s = seed >>> 0;
  return () => ((s = (Math.imul(s, 1664525) + 1013904223) >>> 0) / 2 ** 32);
}

/** Deterministic ids; `tag` keeps two peers' sequences disjoint (the real mint is a CSPRNG, so collisions never happen). */
export function seededMint(seed: number): () => NodeId {
  const r = rng(seed);
  return () => {
    let s = "";
    for (let i = 0; i < 12; i++) s += B32[Math.floor(r() * 32)];
    return `n_${s}` as NodeId;
  };
}

export class HeadlessPort implements CmPort {
  state: EditorState;
  sync: Sync | null = null;
  constructor(cfg: Partial<ParaConfig>) {
    this.state = EditorState.create({ doc: "", extensions: [paraExtensions(cfg)] });
  }
  dispatch(spec: TransactionSpec) {
    const tr = this.state.update(spec);
    this.state = tr.state;
    this.sync?.onTransaction(tr);
  }
  get text() {
    return this.state.doc.toString();
  }
}

export interface Peer {
  port: HeadlessPort;
  session: Session;
  ref: DocRef;
}

export function headlessPeer(ref: DocRef, cfg: Partial<ParaConfig>): Peer {
  const port = new HeadlessPort(cfg);
  const session = createSession({
    ref,
    port,
    bind: (opts) => {
      const sync = new Sync(ref, port, opts);
      port.sync = sync;
      return { sync, pull: () => sync.pull(), detach: () => sync.detach() };
    },
  });
  return { port, session, ref };
}
