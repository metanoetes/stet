import type { TraceEvent } from "./trace";
import { reduceTrace } from "./trace";

// Slice 6: My voice. The writer's manuscript is the trace with all
// origin === "model" events skipped. Pure: the input is never mutated.

export function myVoice(events: TraceEvent[]): string {
  if (events.length === 0) return "";
  const withoutModel = events.filter((e) => e.origin !== "model");
  return reduceTrace(withoutModel);
}

// The writer-typed prompts, in order, minus empty/whitespace-only
// entries. Pure: returns a new array, never mutates the input.
export function writerPrompts(prompts: string[]): string[] {
  return prompts.filter((p) => p.trim().length > 0);
}
