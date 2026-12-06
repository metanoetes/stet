// Test-only: a heads-off editor peer (EditorState + the same session wiring as the real view), seeded ids, a PRNG.
// The integration test uses a real EditorView; the fuzz uses these so 1000 operations stay fast.
import { EditorState } from "@codemirror/state";
import type { TransactionSpec } from "@codemirror/state";
import { Sync } from "../automerge/cmBinding";
import type { CmPort, DocRef } from "../automerge/cmBinding";
import type { NodeId } from "../core/schema/doc";
import { paraExtensions } from "./paraField";
import type { ParaConfig } from "./paraField";
import { describeChange, deriveEvents } from "./persist";
import type { ChangeDescription } from "./persist";
import { createSession } from "./session";
import type { EventsBatch } from "../core/events";
import type { LocalChange, Session, SessionDeps } from "./session";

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

export function headlessPeer(ref: DocRef, cfg: Partial<ParaConfig>, onLocalChange?: SessionDeps["onLocalChange"]): Peer {
  const port = new HeadlessPort(cfg);
  const session = createSession({
    ref,
    port,
    bind: (opts) => {
      const sync = new Sync(ref, port, opts);
      port.sync = sync;
      return { sync, pull: () => sync.pull(), detach: () => sync.detach() };
    },
    ...(onLocalChange ? { onLocalChange } : {}),
  });
  return { port, session, ref };
}

/** What the persistence layer produces for one local change (S5 tests). */
export interface Recorded {
  c: LocalChange;
  desc: ChangeDescription;
  batch: EventsBatch;
}

/**
 * A peer whose every local change is recorded the way `persistChange` would handle it: the change's bytes and
 * metadata, and the derived Layer 1 batch. The clock is a counter (1000, 1001, ...) so `t_ms` is deterministic.
 */
export function recordedPeer(ref: DocRef, cfg: Partial<ParaConfig>, actorPubkey: string) {
  const log: Recorded[] = [];
  let clock = 1000;
  const peer = headlessPeer(ref, cfg, (c) => {
    const t = ++clock;
    log.push({ c, desc: describeChange(c, t), batch: deriveEvents(c, { actorPubkey, now: () => t }) });
  });
  return { peer, log, clock: () => clock };
}
