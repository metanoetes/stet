import type { TraceEvent } from "./trace";
import { newId, reduceTrace } from "./trace";

export type Proposal = {
  id: string;
  baseSeq: number;
  text: string;
  modelLabel: string;
};

export function stetProposal(
  events: TraceEvent[],
  proposal: Proposal,
  nextSeq: number
): TraceEvent | null {
  const lastSeq = events.length === 0 ? 0 : Math.max(...events.map((e) => e.seq));
  if (proposal.baseSeq !== lastSeq) return null;
  const prior = reduceTrace(events);
  return {
    id: newId(),
    seq: nextSeq,
    t: Date.now(),
    origin: "model",
    kind: "replace",
    from: 0,
    to: prior.length,
    inserted: proposal.text,
    deleted: prior,
    selection: { anchor: 0, head: proposal.text.length },
  };
}
