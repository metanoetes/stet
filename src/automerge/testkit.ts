// Shared fixtures for the Automerge spike tests. Test-only: nothing in the app imports this.
import * as A from "@automerge/automerge/slim";
import { initDoc } from "../core/schema/doc";
import type { StetDoc } from "../core/schema/doc";

/** The NIP-06 vector-0 x-only pubkey: a realistic 64-hex human author. */
export const HUMAN_A = "17162c921dc4d2518f9a101db33695df1afb56ab82f5ff3e5da6eec3ca5cd917";
/** A second human (a future collaborator). */
export const HUMAN_B = "5b2d0c1f9a7e48d3a6c0b1e2f3947586a1b2c3d4e5f60718293a4b5c6d7e8f90";
/** A key that is NOT in the human set: stands in for an agent derived at NIP-06 account 1. */
export const AGENT = "c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00";
export const DOC_ID = "0123456789abcdef0123456789abcdef";

export type Peer = A.Doc<StetDoc>;

/** A fresh doc with `text` as its body, authored by `author`. */
export function docWith(text: string, author = HUMAN_A): Peer {
  let d = initDoc(DOC_ID, { author });
  d = A.change(d, (x) => {
    A.splice(x, ["body"], 0, 0, text);
  });
  return d;
}

/** A second replica of `d` with its own random actor and the given author. */
export function fork(d: Peer, author: string): Peer {
  return A.clone(d, { author });
}

/** Merge both ways (clone first: merge freezes its arguments). Returns [aSeesB, bSeesA]. */
export function exchange(a: Peer, b: Peer): [Peer, Peer] {
  const aM = A.merge(A.clone(a), A.clone(b));
  const bM = A.merge(A.clone(b), A.clone(a));
  return [aM, bM];
}
