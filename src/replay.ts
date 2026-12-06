import type { TraceEvent } from "./trace";
import { reduceTrace } from "./trace";

/**
 * Reconstruct the manuscript text after the first `i + 1` events
 * (i.e. events[0..i] inclusive). `i` of -1 yields the empty document.
 * Pure: never mutates the event list.
 */
export function replayAt(events: readonly TraceEvent[], i: number): string {
  const upto = i < 0 ? [] : events.slice(0, Math.min(i + 1, events.length));
  return reduceTrace(upto);
}

/** The frontier index is the last event; replay of everything. */
export function replayAll(events: readonly TraceEvent[]): string {
  return replayAt(events, events.length - 1);
}

/**
 * True when `events` replayed to `i` matches the given text.
 * Useful for assertions and debugging the reducer.
 */
export function replayMatches(
  events: readonly TraceEvent[],
  i: number,
  text: string
): boolean {
  return replayAt(events, i) === text;
}
