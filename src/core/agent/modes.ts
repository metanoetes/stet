// The margin agent's modes, pure (Phase 4 slice B; docs/active-mode.md). No DOM, no Tauri, no clock: every function takes
// the time it needs as an argument, like everything in `core/`.
//
// What lives here, and what does NOT:
//   - the three modes and the one honest sentence each. The *gate* (which recipe a mode may run) is Rust's
//     `core::recipes::allowed_recipes`, a table lookup in the runner; this file only DESCRIBES it. A description that
//     drifts from the table is a documentation bug, never a way to reach a recipe: the webview cannot name a recipe to run.
//   - when the webview asks for a pass (`passDue`). The thresholds that decide whether a pass produces a card are Rust's
//     and are numbers over local rows; this is only the pacing of the question.
//   - the document snapshot a pass carries (`buildSnapshot`): Rust cannot read a paragraph, so the webview sends them.
import * as A from "@automerge/automerge/slim";
import { paraEntriesOf } from "../events/derive";
import { provenanceSpans } from "../attribution/marks";
import type { CardTrigger, RecipeName } from "../proposals/state";
import type { StetDoc } from "../schema/doc";

export type AgentMode = "summoned" | "active_drafting" | "active_revising";

export const MODE_ORDER: readonly AgentMode[] = ["summoned", "active_drafting", "active_revising"];

export interface ModeInfo {
  id: AgentMode;
  label: string;
  /** One line: what this mode may do. Drafting is written to read as the quieter of the two Active modes. */
  description: string;
  /** The recipes it lists (mirrors Rust `allowed_recipes`; asserted against the Rust table's own test names in the notes). */
  recipes: readonly RecipeName[];
}

export const MODES: Readonly<Record<AgentMode, ModeInfo>> = {
  summoned: {
    id: "summoned",
    label: "Summoned",
    description: "Speaks only when you ask. Never interrupts.",
    recipes: [],
  },
  active_drafting: {
    id: "active_drafting",
    label: "Active — Drafting",
    description: "The quiet one. Only if you stop for a long while, or loop on one paragraph; a first draft is not policed.",
    recipes: ["stall_bridge", "loop_breaker"],
  },
  active_revising: {
    id: "active_revising",
    label: "Active — Revising",
    description: "Standard help while you revise: also big cuts, phrasing you dropped and drifted back toward, and voice drift.",
    recipes: ["undo_fork", "cut_check", "voice_drift", "loop_breaker", "stall_bridge"],
  },
};

/** The promises that hold in every Active mode, stated once where the author picks one. */
export const ACTIVE_PROMISES =
  "Margin only: it never edits your text. At most one note at a time, six an hour; dismiss one and that paragraph stays quiet, dismiss two and the document does.";

export const RECIPE_LABEL: Readonly<Record<RecipeName, string>> = {
  stall_bridge: "stall bridge",
  loop_breaker: "loop breaker",
  undo_fork: "undo fork",
  cut_check: "cut check",
  voice_drift: "voice drift",
};

/** One line per recipe: what it noticed. Shown on the card beside the trigger. */
export const RECIPE_NOTICED: Readonly<Record<RecipeName, string>> = {
  stall_bridge: "You stopped at the end of this paragraph.",
  loop_breaker: "This paragraph has been rewritten several times in a short while.",
  undo_fork: "An earlier phrasing here was dropped, and your later edits drifted back toward it.",
  cut_check: "A large passage was cut from this paragraph and nothing replaced it.",
  voice_drift: "Your recent edits moved away from your usual voice.",
};

/** "stall bridge · ¶3 · burst 12": the card names what fired it (docs/active-mode.md §6). */
export function triggerLine(t: CardTrigger, paraNumber: number | null): string {
  const where = paraNumber !== null ? `¶${paraNumber}` : "a paragraph that is gone";
  const row = t.burstId !== undefined ? `burst ${t.burstId}` : t.lineageId !== undefined ? `lineage ${t.lineageId}` : "no row";
  const how = t.origin === "whole_work" ? "Whole-Work Upgrade" : "Active mode";
  return `${RECIPE_LABEL[t.recipe]} · ${where} · ${row} · ${how}`;
}

// ---------------------------------------------------------------------------------------------------------------------
// pacing

/** The author must have been still this long: longer than Layer 2's pause (4 s), so a card never lands mid-sentence. */
export const IDLE_BEFORE_PASS_MS = 6_000;
/** At most one question per this long: a pass that finds nothing is cheap (reads only) but not free, and a model call is. */
export const MIN_PASS_GAP_MS = 15_000;

export interface PassPacing {
  mode: AgentMode;
  replaying: boolean;
  /** A pass or sweep is already running (here, or — per the session view — in Rust). */
  busy: boolean;
  hasVault: boolean;
  nowMs: number;
  /** The last local change, or null when none this session. */
  lastEditMs: number | null;
  lastPassMs: number | null;
}

export type PassDecision = { run: true } | { run: false; why: "summoned" | "replaying" | "busy" | "no_vault" | "typing" | "too_soon" };

/**
 * Should the pane ask Rust for a pass now? Cheap checks first; "never while replaying" and "never in Summoned" are
 * checked before anything about time. Rust re-checks all of it (a mode it does not list is never evaluated), so a pane
 * that got this wrong would only waste a read, never reach a recipe.
 */
export function passDue(p: PassPacing): PassDecision {
  if (p.mode === "summoned") return { run: false, why: "summoned" };
  if (p.replaying) return { run: false, why: "replaying" };
  if (!p.hasVault) return { run: false, why: "no_vault" };
  if (p.busy) return { run: false, why: "busy" };
  if (p.lastEditMs !== null && p.nowMs - p.lastEditMs < IDLE_BEFORE_PASS_MS) return { run: false, why: "typing" };
  if (p.lastPassMs !== null && p.nowMs - p.lastPassMs < MIN_PASS_GAP_MS) return { run: false, why: "too_soon" };
  return { run: true };
}

// ---------------------------------------------------------------------------------------------------------------------
// the snapshot a pass carries

export type ParagraphOrigin = "human" | "accepted_ai" | "mixed";

export interface SnapshotParagraph {
  node_id: string;
  text: string;
  origin: ParagraphOrigin;
}

/** Rust `AgentSnapshotIn` (snake_case, strict). */
export interface AgentSnapshot {
  doc_id: string;
  paragraphs: SnapshotParagraph[];
  base_heads: string[];
  replaying: boolean;
}

/**
 * The live document as the agent should read it: every paragraph with who wrote it, and the heads it was read at.
 * `accepted_ai` = the whole paragraph carries an `ai` mark the author took as proposed; `mixed` = it carries one in part,
 * or the author rewrote the proposal first (`ai_modified`); otherwise `human`. Derived from the document's marks on
 * every call, never from a copy.
 */
export function buildSnapshot(doc: A.Doc<StetDoc>, docId: string, replaying: boolean): AgentSnapshot {
  const body = typeof doc.body === "string" ? doc.body : "";
  const spans = provenanceSpans(doc);
  const paragraphs = paraEntriesOf(doc).map((p) => {
    const text = body.slice(p.start, p.end);
    const mine = spans.filter((s) => s.start < p.end && s.end > p.start);
    let origin: ParagraphOrigin = "human";
    if (mine.length > 0) {
      const whole = text.length > 0 && mine.length === 1 && mine[0]!.start <= p.start && mine[0]!.end >= p.end && !mine[0]!.modified;
      origin = whole ? "accepted_ai" : "mixed";
    }
    return { node_id: p.id, text, origin };
  });
  return { doc_id: docId, paragraphs, base_heads: [...A.getHeads(doc)], replaying };
}

// ---------------------------------------------------------------------------------------------------------------------
// what Rust answers (camelCase, like every response)

export interface AgentSessionView {
  mode: AgentMode;
  mutedRecipes: RecipeName[];
  busy: boolean;
  sessionStartMs: number;
}

export interface AgentSkip {
  code: string;
  message: string;
}

export interface AgentTurn {
  recipe: RecipeName;
  nodeId: string;
  triggerKey: string;
  outcome: "card" | "no_op" | "failed";
  proposalId: string | null;
  reason: string | null;
  attempts: number;
}

export interface AgentPassResult {
  skipped: AgentSkip | null;
  held: string[];
  fired: number;
  turn: AgentTurn | null;
  stopped: string | null;
}

export interface AgentSweepResult {
  skipped: AgentSkip | null;
  turns: AgentTurn[];
  cards: number;
  cancelled: boolean;
  capped: boolean;
  held: string[];
  stopped: string | null;
}

export const SUMMONED_SESSION = (): AgentSessionView => ({ mode: "summoned", mutedRecipes: [], busy: false, sessionStartMs: 0 });

/** One sentence for the mode bar about the last pass, or null when there is nothing worth saying. */
export function passNote(r: AgentPassResult): string | null {
  if (r.skipped) return r.skipped.code === "summoned" || r.skipped.code === "busy" ? null : r.skipped.message;
  if (r.stopped) return `The writing agent could not be reached: ${r.stopped}`;
  if (!r.turn) return null;
  if (r.turn.outcome === "card") return `Left a ${RECIPE_LABEL[r.turn.recipe]} note.`;
  if (r.turn.outcome === "no_op") return `Looked at a ${RECIPE_LABEL[r.turn.recipe]} trigger and chose to say nothing.`;
  return `A ${RECIPE_LABEL[r.turn.recipe]} note was refused by the validator and never shown (${r.turn.reason ?? "no reason recorded"}).`;
}

export function sweepNote(r: AgentSweepResult): string {
  if (r.skipped) return r.skipped.message;
  const made = `${r.cards} note${r.cards === 1 ? "" : "s"}`;
  if (r.cancelled) return `Cancelled. ${made} made so far, and left in place.`;
  if (r.stopped) return `Stopped: ${r.stopped}. ${made} made.`;
  if (r.capped) return `Done: ${made}, the most one sweep makes. There may be more to find.`;
  return r.turns.length === 0 && r.cards === 0 ? "Nothing in this document triggered a recipe." : `Done: ${made}.`;
}
