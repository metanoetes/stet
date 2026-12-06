import type { TraceEvent } from "./trace";
import { reduceTrace } from "./trace";
import { projectGhosts } from "./ghosts";

export const DEFAULT_MAX_CHARS = 4000;

export type CompiledContext = {
  text: string;
  eventCount: number;
  omitted: number;
  origins: Record<string, number>;
};

type DigestItem = {
  seq: number;
  line: string;
  priority: number; // higher = kept longer; composition lowest
};

export function compileContext(events: TraceEvent[], opts?: { maxChars?: number }): CompiledContext {
  const maxChars = opts?.maxChars ?? DEFAULT_MAX_CHARS;

  // Pure: sort a copy, never mutate input or events.
  const sorted = [...events].sort((a, b) => a.seq - b.seq);

  const origins: Record<string, number> = {};
  for (const ev of sorted) {
    origins[ev.origin] = (origins[ev.origin] ?? 0) + 1;
  }

  const manuscript = reduceTrace(sorted);

  // Build digest candidates (never raw JSONL).
  const candidates: DigestItem[] = [];

  // Ghosts: use the existing projection, not a second log.
  const ghostSeqs = new Map<number, TraceEvent>();
  for (const ev of sorted) ghostSeqs.set(ev.seq, ev);
  for (const g of projectGhosts(sorted)) {
    const ev = ghostSeqs.get(g.seq);
    const origin = ev ? ` [${ev.origin}]` : "";
    candidates.push({
      seq: g.seq,
      line: `ghost (deleted in process)${origin}: ${g.deleted}`,
      priority: 2,
    });
  }

  for (const ev of sorted) {
    if (ev.kind === "select") continue; // never in the digest
    if (ev.kind === "composition" && ev.inserted === "" && ev.deleted === "") continue;
    if (ev.kind === "paste") {
      candidates.push({
        seq: ev.seq,
        line: `paste [${ev.origin}]: ${ev.inserted}`,
        priority: 2,
      });
      continue;
    }
    if (ev.kind === "composition") {
      // Real composition splice: one unit, lowest priority when bounding.
      candidates.push({
        seq: ev.seq,
        line: `composition [${ev.origin}]: + ${ev.inserted}${ev.deleted ? ` - ${ev.deleted}` : ""}`,
        priority: 1,
      });
      continue;
    }
    if (ev.origin === "human" && ev.kind === "insert" && ev.inserted !== "") {
      candidates.push({
        seq: ev.seq,
        line: `insert [${ev.origin}]: ${ev.inserted}`,
        priority: 2,
      });
    }
    // Deletes that are ghosts are already covered by projectGhosts.
  }

  // Bound the digest: newest-first walk over high-priority candidates.
  // On the first overflow, the overflowing item and every remaining older
  // high-priority candidate are omitted; all deferred composition items are
  // omitted too. Nothing older sneaks back in after the cut.
  const byRecency = [...candidates].sort((a, b) => b.seq - a.seq);
  const high = byRecency.filter((c) => c.priority >= 2);
  const deferred = byRecency.filter((c) => c.priority < 2);
  const keep: DigestItem[] = [];
  let used = 0;
  let omitted = 0;
  let cut = false;
  for (const c of high) {
    if (cut) {
      omitted += 1;
      continue;
    }
    if (used + c.line.length > maxChars) {
      cut = true;
      omitted += 1;
      continue;
    }
    keep.push(c);
    used += c.line.length;
  }
  // Deferred composition: only with whatever budget remains; all omitted once cut.
  for (const c of deferred) {
    if (cut) {
      omitted += 1;
      continue;
    }
    if (used + c.line.length > maxChars) {
      cut = true;
      omitted += 1;
      continue;
    }
    keep.push(c);
    used += c.line.length;
  }

  keep.sort((a, b) => a.seq - b.seq);

  const parts: string[] = [];
  parts.push("## Manuscript");
  parts.push(manuscript);
  parts.push("## Process");
  for (const c of keep) parts.push(c.line);
  if (omitted > 0) parts.push(`omitted ${omitted}`);

  return {
    text: parts.join("\n"),
    eventCount: events.length,
    omitted,
    origins,
  };
}
