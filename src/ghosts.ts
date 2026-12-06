import type { TraceEvent } from "./trace";

export const DEFAULT_MIN_CHARS = 12;

export type Ghost = {
  deleted: string;
  from: number;
  seq: number;
  t: number;
};

export function projectGhosts(events: TraceEvent[], opts?: { minChars: number }): Ghost[] {
  const minChars = opts?.minChars ?? DEFAULT_MIN_CHARS;
  const sorted = [...events].sort((a, b) => a.seq - b.seq);
  const reversed = new Set<string>();
  for (const ev of sorted) {
    if (ev.kind === "reversal" && ev.reversalOf) {
      reversed.add(ev.reversalOf);
    }
  }
  const ghosts: Ghost[] = [];
  for (const ev of sorted) {
    if (ev.deleted.length >= minChars && !reversed.has(ev.id)) {
      ghosts.push({ deleted: ev.deleted, from: ev.from, seq: ev.seq, t: ev.t });
    }
  }
  return ghosts;
}
