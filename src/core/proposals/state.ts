// Margin proposals, pure (Phase 4 slice A; docs/margin-and-modes.md §2-3). No DOM, no Tauri, no Automerge, no clock.
//
// The wire shapes mirror Rust `store::proposals` (camelCase). `stale` is NEVER a stored resolution: it is computed here,
// from what the caller sees of the document now, by exactly the rule Rust's `core::proposals::staleness` implements
// (the two are kept identical by `proposals.test.ts` and by the Rust unit tests of the same cases).

export type Resolution = "accepted" | "modified" | "dismissed";
export type StaleReason = "heads_changed" | "node_text_changed";

/** The five margin-agent recipes (Rust `core::recipes::Recipe`, snake_case on the wire). */
export type RecipeName = "undo_fork" | "cut_check" | "voice_drift" | "loop_breaker" | "stall_bridge";

/**
 * What fired an agent-initiated card (Rust `core::recipes::Trigger`, camelCase): the recipe, the paragraph, and the one
 * row that fired it. `origin` says whether Active Mode noticed on its own or the author ran a Whole-Work Upgrade.
 */
export interface CardTrigger {
  recipe: RecipeName;
  nodeId: string;
  burstId?: number;
  lineageId?: string;
  origin: "active" | "whole_work";
}

/** The ids a validated card cites; every one is a row the app can show (Rust `Evidence`). */
export interface CardEvidence {
  lineageIds: string[];
  burstIds: number[];
}

/** Rust `ProposalOut`. */
export interface ProposalDto {
  proposalId: string;
  threadId: string | null;
  docId: string;
  nodeId: string;
  agentPubkey: string;
  baseHeads: string[];
  beforeText: string;
  proposedText: string;
  createdMs: number;
  resolution: Resolution | null;
  resolvedMs: number | null;
  finalText: string | null;
  acceptedChangeHash: string | null;
  resolvedTx: number | null;
  /** The later proposal that replaced this one (a recompute). Derived in Rust, never stored. */
  supersededBy: string | null;
  /** `edit`: Accept / Modify / Dismiss. `comment`: Dismiss only; `proposedText` is its body, never applied. */
  kind: "edit" | "comment";
  /** What fired the margin agent to write this. `null` = the author asked for it. */
  trigger: CardTrigger | null;
  rationale: string | null;
  evidence: CardEvidence | null;
}

export interface MessageDto {
  msgId: string;
  authorPubkey: string;
  body: string;
  createdMs: number;
}

/** The kinds `thread_edges` accepts (`docs/thread-dag.md` §1). */
export type CausalEdgeKind = "reply" | "merge";
export type AssociativeEdgeKind = "contradicts" | "echoes" | "tag";
export type EdgeKind = CausalEdgeKind | AssociativeEdgeKind;

/** Rust `EdgeOut`. `reply`/`merge` nest; the associative kinds never do. */
export interface EdgeDto {
  childMsgId: string;
  parentMsgId: string;
  kind: EdgeKind;
}

/** Rust `ThreadOut`. `edges` is empty for a flat thread (slice A's shape). */
export interface ThreadDto {
  threadId: string;
  docId: string;
  nodeId: string;
  status: "open" | "resolved";
  createdMs: number;
  messages: MessageDto[];
  edges: EdgeDto[];
}

export type ProposalState =
  | { kind: "pending" }
  | { kind: "stale"; reason: StaleReason }
  | { kind: "accepted" }
  | { kind: "modified" }
  | { kind: "dismissed" };

/** Heads are order-insensitive sets of change hashes. */
export function sameHeads(a: readonly string[], b: readonly string[]): boolean {
  const x = [...new Set(a)].sort();
  const y = [...new Set(b)].sort();
  return x.length === y.length && x.every((h, i) => h === y[i]);
}

/**
 * Both stale conditions of §3: current heads differ from `baseHeads`, OR the anchored node's text is no longer
 * `beforeText`. `nodeText` is null when the node is not a live paragraph any more, which is a changed node.
 * Heads are reported first when both hold. `null` = fresh.
 */
export function staleness(
  p: Pick<ProposalDto, "baseHeads" | "beforeText">,
  currentHeads: readonly string[],
  nodeText: string | null,
): StaleReason | null {
  if (!sameHeads(p.baseHeads, currentHeads)) return "heads_changed";
  return nodeText === p.beforeText ? null : "node_text_changed";
}

/** A resolved proposal is never stale; a pending one is stale or pending, computed now. */
export function proposalState(p: ProposalDto, currentHeads: readonly string[], nodeText: string | null): ProposalState {
  if (p.resolution === "accepted") return { kind: "accepted" };
  if (p.resolution === "modified") return { kind: "modified" };
  if (p.resolution === "dismissed") return { kind: "dismissed" };
  const reason = staleness(p, currentHeads, nodeText);
  return reason ? { kind: "stale", reason } : { kind: "pending" };
}

export const STALE_COPY: Readonly<Record<StaleReason, string>> = {
  heads_changed: "The document changed after this was proposed, so it can no longer be applied safely.",
  node_text_changed: "This paragraph changed after this was proposed, so it can no longer be applied safely.",
};
