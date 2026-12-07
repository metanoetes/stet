// The `ai` mark on `body`: Phase-1 SHAPE only (decision #9: spike it, do not productize).
// No product UI, no acceptance flow. Phase 4 writes these when a human accepts a proposal.
//
// The value is the opaque proposal id (a scalar): Automerge 3.5.0 types MarkValue as a scalar, so PROPOSAL §3's
// `{ proposal, modified }` object is not representable (see PHASE1-NOTES S3). It carries no pubkey, prompt or text.
import * as A from "@automerge/automerge/slim";
import { randomBase32 } from "../schema/doc";
import type { StetDoc } from "../schema/doc";

export const AI_MARK = "ai";
/** Phase 4 companion mark: value `"1"` on a span the author edited after `Modify` (docs/margin-and-modes.md §2).
 *  Present in Phase 1 as a name only; nothing writes it yet. Two scalar marks because Automerge rejects objects. */
export const AI_MODIFIED_MARK = "ai_modified";

/** An opaque proposal id for the mark value. Not a key, not derived from content. */
export function agentMarkId(): string {
  return `p_${randomBase32(12)}`;
}

/** Mark [start, end) of `body` as accepted-AI text. Call inside change(). expand:"none": edits at the edges are human. */
export function markAi(d: StetDoc, start: number, end: number, proposal: string): void {
  A.mark(d, ["body"], { start, end, expand: "none" }, AI_MARK, proposal);
}

export interface AiSpan {
  start: number;
  end: number;
  proposal: string;
}

export interface ProvenanceSpan extends AiSpan {
  /** The span also carries `ai_modified = "1"`: the author rewrote the proposal before it landed. */
  modified: boolean;
}

/**
 * The `ai` spans with whether each also carries `ai_modified`. Derived from the document's marks on every call; the
 * margin and the editor's underline read this and never keep their own copy.
 */
export function provenanceSpans(doc: A.Doc<StetDoc>): ProvenanceSpan[] {
  const all = A.marks(doc, ["body"]);
  const modified = all.filter((m) => m.name === AI_MODIFIED_MARK && m.value === "1");
  return all
    .filter((m) => m.name === AI_MARK && typeof m.value === "string")
    .map((m) => ({
      start: m.start,
      end: m.end,
      proposal: m.value as string,
      modified: modified.some((x) => x.start < m.end && x.end > m.start),
    }));
}

export function aiSpans(doc: A.Doc<StetDoc>): AiSpan[] {
  return A.marks(doc, ["body"])
    .filter((m) => m.name === AI_MARK && typeof m.value === "string")
    .map((m) => ({ start: m.start, end: m.end, proposal: m.value as string }));
}
