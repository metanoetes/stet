// Applying a proposal to the document: the ONLY place a proposal's text becomes an Automerge change.
//
// Phase 4 slice A, docs/margin-and-modes.md §2-3. Three rules are enforced here, by structure rather than by order:
//
//   1. THE CHECK AND THE APPLY ARE ONE CLOSURE. Staleness (heads == base_heads, and the anchored paragraph's text ==
//      before_text) is evaluated at the top of the `A.change` callback and the splice follows it in the same
//      synchronous call. There is no `await`, no timer and no callback into the editor between the two. A check that
//      lived outside the callback would be a TOCTOU decoration: this one cannot be separated from the write.
//      As a second line, the result is installed only if `ref.doc` is still the very document the change was built on
//      (`ref.doc === base`); if anything replaced it in between, the change is discarded, never installed. The test
//      seam `hooks.betweenCheckAndApply` exists to prove that line; production passes nothing.
//   2. THE CHANGE IS HUMAN-AUTHORED. It is made with `A.change` on the session's own document, whose `author` is the
//      human key. This module has no way to name another actor or author, so `assertNoAgentAuthors` holds after it.
//   3. ONE CHANGE. The splice, the two scalar marks (`ai` = proposal id, `ai_modified` = "1" only for Modify) and any
//      witness re-pointing the splice made necessary are in the same change. Not two, not "text then marks".
//
// What it does NOT do: it does not persist (the caller's `onLocalChange` does, with the same hook the editor uses for
// every other local change), and it does not touch CodeMirror directly (`session.pull()` brings the view along, as it
// does for a remote change). It never calls `view.focus()`: applying from the margin must not steal the cursor.
import * as A from "@automerge/automerge/slim";
import type { DocRef } from "../automerge/cmBinding";
import { AI_MARK, AI_MODIFIED_MARK } from "../core/attribution/marks";
import { resolveAnchors, splitParagraphs } from "../core/nodes";
import { sameHeads } from "../core/proposals/state";
import type { StaleReason } from "../core/proposals/state";
import { spanDiff } from "../core/proposals/diff";
import { readWitnesses } from "../core/schema/doc";
import type { StetDoc } from "../core/schema/doc";
import { writeOps } from "./anchors";
import type { LocalChange, Session } from "./session";

const BODY: A.Prop[] = ["body"];

export interface ApplyInput {
  /** The proposal id: the value of the `ai` mark. */
  proposalId: string;
  nodeId: string;
  /** The heads the proposal was computed against. */
  baseHeads: readonly string[];
  /** The paragraph text the proposal was computed against. */
  beforeText: string;
  /** What lands: `proposed_text` for Accept, `final_text` for Modify. Verbatim. */
  text: string;
  /** Modify: the span also carries `ai_modified = "1"`. */
  modified: boolean;
}

export type ApplyRefusal =
  | { reason: StaleReason }
  /** Another change replaced the document between the check and the install: discarded. */
  | { reason: "raced" }
  /** The editor is showing a historical state. Acceptance is deliberate; it never happens in replay. */
  | { reason: "replaying" }
  /** The editor text is not the document's (a remote change is merged but not pulled). Pull first, then ask again. */
  | { reason: "editor_not_in_sync" }
  /** The replacement would not leave exactly one paragraph in the place of the old one. */
  | { reason: "invalid_text"; detail: string };

export type ApplyResult =
  | {
      ok: true;
      /** The human's change that carries the text: what the store records as `accepted_change_hash`. */
      changeHash: string;
      /** The paragraph text read INSIDE the change callback, just before the splice (the Rust-side attestation). */
      observedNodeText: string;
      before: A.Doc<StetDoc>;
      after: A.Doc<StetDoc>;
    }
  | ({ ok: false } & ApplyRefusal);

export interface ApplyHooks {
  /**
   * TEST SEAM. Called inside the change callback after the check passed and before the splice. A test uses it to put
   * another change into `ref.doc` at exactly the point a TOCTOU race would; the result must then be discarded.
   */
  betweenCheckAndApply?: () => void;
}

export interface ApplyContext {
  ref: DocRef;
  session: Session;
  /** The editor's persistence hook, called synchronously after the change landed (same turn). */
  onLocalChange?: (c: LocalChange) => void;
  isReplaying?: () => boolean;
}

/** Thrown inside the callback to abort the change (Automerge discards it); caught below and reported as a refusal. */
class Abort extends Error {
  constructor(readonly refusal: ApplyRefusal) {
    super(`proposal not applied: ${refusal.reason}`);
  }
}

export function applyProposalChange(ctx: ApplyContext, input: ApplyInput, hooks: ApplyHooks = {}): ApplyResult {
  const { ref, session } = ctx;
  if (ctx.isReplaying?.()) return { ok: false, reason: "replaying" };
  if (!session.sync.inSync()) return { ok: false, reason: "editor_not_in_sync" };
  if (input.text === input.beforeText || /\n[ \t]*(\r?\n|$)|^[ \t]*\n/.test(input.text) || input.text.trim() === "") {
    return { ok: false, reason: "invalid_text", detail: "a replacement is one non-empty paragraph that differs from the old one" };
  }

  const base = ref.doc;
  let observed = "";
  const patches: A.Patch[] = [];
  let after: A.Doc<StetDoc>;
  try {
    after = A.change(base, (d) => {
      // ---- CHECK (same closure as the apply below; nothing can run between them) -------------------------------------
      // `base` is the immutable document this very change is built on, so reading it here reads the state the splice
      // will be applied to.
      if (!sameHeads(A.getHeads(base), input.baseHeads)) throw new Abort({ reason: "heads_changed" });
      const resolved = resolveAnchors(base.body, readWitnesses(base));
      const block = resolved.blocks.find((b) => b.id === input.nodeId);
      const current = block ? base.body.slice(block.start, block.end) : null;
      if (!block || current !== input.beforeText) throw new Abort({ reason: "node_text_changed" });
      observed = current;

      hooks.betweenCheckAndApply?.();

      // ---- APPLY: one splice of the minimal differing span, then the marks, in this same change --------------------
      const diff = spanDiff(input.beforeText, input.text);
      const at = block.start + diff.prefix;
      A.splice(d, BODY, at, diff.removed.length, diff.inserted);
      if (diff.removed.length > 0) patches.push({ action: "del", path: ["body", at], length: diff.removed.length });
      if (diff.inserted.length > 0) patches.push({ action: "splice", path: ["body", at], value: diff.inserted });

      const start = block.start;
      const end = start + input.text.length;
      // The replacement must leave exactly one paragraph where the old one was: same count, same extent. A proposal
      // that starts a heading or opens a code fence would restructure the document; that is refused, not applied.
      const post = splitParagraphs(d.body);
      const here = post.find((b) => b.start === start);
      if (post.length !== resolved.blocks.length || !here || here.end !== end) {
        throw new Abort({ reason: "invalid_text", detail: "the replacement would change the paragraph structure" });
      }
      A.mark(d, BODY, { start, end, expand: "none" }, AI_MARK, input.proposalId);
      if (input.modified) A.mark(d, BODY, { start, end, expand: "none" }, AI_MODIFIED_MARK, "1");

      // The splice may have taken the paragraph's witness character with it (the first letter changed): re-point it,
      // here, so identity survives in this change rather than in a second one.
      const refreshed = resolveAnchors(d.body, readWitnesses(d));
      writeOps(
        d,
        refreshed.refresh.map((id) => ({ op: "witness" as const, id, at: refreshed.blocks.find((b) => b.id === id)!.witness })),
      );
    });
  } catch (e) {
    if (e instanceof Abort) return { ok: false, ...e.refusal };
    throw e;
  }

  // Second line: install only the document the change was built on. Anything else that replaced `ref.doc` while the
  // callback ran wins, and this change is discarded rather than clobbering it.
  if (ref.doc !== base) return { ok: false, reason: "raced" };
  ref.doc = after;

  const bytes = A.getLastLocalChange(after);
  if (!bytes) throw new Error("applied a proposal but the document recorded no local change");
  const changeHash = A.decodeChange(bytes).hash;
  ctx.onLocalChange?.({ before: base, after, patches, tr: null });
  // Bring CodeMirror along exactly as for a remote change. No focus, no selection change beyond mapping.
  session.pull();
  return { ok: true, changeHash, observedNodeText: observed, before: base, after };
}
