// Ghost View's reading logic (Phase 3 slice C). Pure: no DOM, no Tauri, no clock, no randomness, no I/O.
//
// Rust (`store::ghost`) answers three read-only queries; this file turns one of them, a paragraph's lineage walk, into
// the model the panel draws, and decides which of the honest empty states applies. Nothing here writes, and nothing
// here can resurrect a paragraph: a paragraph that is deleted or merged away has `witness !== "alive"` and the model
// says its text is gone; the only text it ever carries for such a paragraph is what the extractor *recorded* at the
// time (`before_state` / `after_state`), and it is labelled as a record.

/** `l3_lineage.classification` (`0001_init.sql`). */
export const CLASSIFICATIONS = ["refinement", "tone_shift", "abandoned_branch", "ai_rejection", "structural_cut"] as const;
export type Classification = (typeof CLASSIFICATIONS)[number];

/** `l3_lineage.ai_involvement`. */
export type AiInvolvement = "none" | "accepted_ai_suggestion" | "modified_ai_suggestion" | "rejected_ai_suggestion";

/** `nodes.born_kind`. */
export type BornKind = "init" | "split" | "paste" | "move" | "repair";

/** What became of a paragraph (Rust `store::ghost::Witness`). */
export type NodeWitness = "alive" | "merged_into" | "deleted";

/** One `l3_lineage` row on the wire (Rust `LineageRowOut`). */
export interface LineageRowDto {
  lineageId: string;
  nodeId: string;
  /** `[tx_first, tx_last]`: the evidence pointer into Layer 1. */
  txRange: [number, number];
  classification: Classification;
  beforeState: string;
  afterState: string;
  inferredIntent: string;
  aiInvolvement: AiInvolvement;
  modelId: string;
  createdMs: number;
}

/** One paragraph of the walk, as `nodes` records it (Rust `WalkNodeOut`). There is deliberately no text field. */
export interface LineageNodeDto {
  nodeId: string;
  witness: NodeWitness;
  bornKind: BornKind;
  bornTx: number;
  /** Split-from / moved-from. */
  parentId: string | null;
  /** The paragraph this one was split from (`parentId` when `bornKind === "split"`). */
  splitFrom: string | null;
  mergedInto: string | null;
  endTx: number | null;
  /** How many of the answer's `lineage` rows belong to this paragraph. */
  lineageCount: number;
}

/** `lineage_for_node`'s answer. */
export interface LineageForNodeDto {
  nodeId: string;
  /** Oldest first; the paragraph's own rows and those of every paragraph in its walk. */
  lineage: LineageRowDto[];
  /** The paragraph first (when the document has it), then the rest by birth. */
  nodes: LineageNodeDto[];
}

/** One timeline milestone (Rust `LineageMilestoneOut`). */
export interface LineageMilestoneDto {
  lineageId: string;
  nodeId: string;
  txFirst: number;
  classification: Classification;
  /** True when the burst containing `txFirst` was flagged high-friction. */
  highFriction: boolean;
}

/** What the gutter needs per paragraph that has history (Rust `ParagraphMarkOut`). */
export interface ParagraphMarkDto {
  nodeId: string;
  lineageCount: number;
  lastClassification: Classification;
}

export const EMPTY_LINEAGE = (nodeId: string): LineageForNodeDto => ({ nodeId, lineage: [], nodes: [] });

// ---------------------------------------------------------------------------------------------------------------------
// classification: a shape, never a colour alone

const GLYPH: Record<Classification, string> = {
  refinement: "◆",
  tone_shift: "≈",
  abandoned_branch: "⑂",
  ai_rejection: "⊘",
  structural_cut: "✂",
};

const LABEL: Record<Classification, string> = {
  refinement: "Refinement",
  tone_shift: "Tone shift",
  abandoned_branch: "Abandoned branch",
  ai_rejection: "AI rejection",
  structural_cut: "Structural cut",
};

/** One distinct glyph per classification. An unknown value (a future vocabulary) still gets a visible mark. */
export function classificationGlyph(c: string): string {
  return (GLYPH as Record<string, string | undefined>)[c] ?? "•";
}

export function classificationLabel(c: string): string {
  return (LABEL as Record<string, string | undefined>)[c] ?? c;
}

const INVOLVEMENT: Record<AiInvolvement, string | null> = {
  none: null,
  accepted_ai_suggestion: "You accepted an AI suggestion here.",
  modified_ai_suggestion: "You edited an AI suggestion here.",
  rejected_ai_suggestion: "You rejected an AI suggestion here.",
};

/** A sentence for `ai_involvement`, or null when the AI was not involved (nothing to say). */
export function involvementSentence(a: string): string | null {
  return (INVOLVEMENT as Record<string, string | null | undefined>)[a] ?? null;
}

// ---------------------------------------------------------------------------------------------------------------------
// is there a model to extract lineage at all?

/** The slice of a model config this decision reads (a `ModelConfigDto` fits). */
export interface BackgroundConfigLike {
  configId: string;
  kind: string;
  modelId: string;
  enabled: boolean;
  keyPresent: boolean;
}

/**
 * `ready`: the Background/Lineage slot is switched on, names a model, and (for a cloud provider) has a key.
 * `not_configured`: it is not, so the lineage layer cannot run. `unknown`: Settings could not be read.
 */
export type AiState = "ready" | "not_configured" | "unknown";

const NEEDS_KEY: Record<string, boolean> = { ollama: false, "openai-compatible": true, anthropic: true, gemini: true };

export function aiStateOf(configs: readonly BackgroundConfigLike[] | null): AiState {
  if (configs === null) return "unknown";
  const bg = configs.find((c) => c.configId === "background");
  if (!bg || !bg.enabled || bg.modelId.trim().length === 0) return "not_configured";
  if ((NEEDS_KEY[bg.kind] ?? true) && !bg.keyPresent) return "not_configured";
  return "ready";
}

// ---------------------------------------------------------------------------------------------------------------------
// the model

/** Which of Ghost View's four situations applies. Each has its own copy; none is a blank panel. */
export type GhostState =
  /** There is lineage to show, and some of it is this paragraph's own. */
  | { kind: "history" }
  /** No row of its own, but it was created by a split, so the parent's history is shown instead of nothing. */
  | { kind: "split_from"; parentId: string }
  /** Nothing to show and the lineage layer cannot run until Settings turns a model on. */
  | { kind: "no_ai" }
  /** Nothing to show yet: the extractor has not analysed this paragraph (a model is, or may be, configured). */
  | { kind: "no_history" };

export interface GhostEntry {
  row: LineageRowDto;
  /** True when the row is this paragraph's own, false when it was inherited through the walk. */
  own: boolean;
  /** How the row's paragraph relates to the one being viewed. */
  relation: "this" | "split_from" | "moved_from" | "became" | "absorbed" | "related";
  /** The row's paragraph (null if the walk did not report it). */
  node: LineageNodeDto | null;
}

export type ChainRole = "ancestor" | "this" | "successor" | "absorbed";

/** One paragraph in the compact "what became what" chain. */
export interface ChainLink {
  nodeId: string;
  role: ChainRole;
  witness: NodeWitness;
  node: LineageNodeDto;
  /** The edge from the PREVIOUS link to this one, in words: "split into", "merged into"... (null for the first link). */
  edge: string | null;
}

export interface GhostModel {
  nodeId: string;
  state: GhostState;
  /** The paragraph itself, as `nodes` knows it. Null when the document has no such paragraph. */
  subject: LineageNodeDto | null;
  /** True when the paragraph's text no longer exists (deleted, or merged into another). Never inferred from anything else. */
  textGone: boolean;
  /** Ancestors (oldest first), the paragraph, then each survivor it became; paragraphs merged in hang off `absorbed`. */
  chain: ChainLink[];
  entries: GhostEntry[];
}

function byId(nodes: readonly LineageNodeDto[]): Map<string, LineageNodeDto> {
  return new Map(nodes.map((n) => [n.nodeId, n] as const));
}

/** Parent edges upward from `start`, nearest first, stopping at a missing parent or a cycle. */
function ancestorsOf(start: LineageNodeDto, nodes: Map<string, LineageNodeDto>): LineageNodeDto[] {
  const out: LineageNodeDto[] = [];
  const seen = new Set<string>([start.nodeId]);
  let cur: LineageNodeDto | undefined = start;
  while (cur?.parentId) {
    const next = nodes.get(cur.parentId);
    if (!next || seen.has(next.nodeId)) break;
    seen.add(next.nodeId);
    out.push(next);
    cur = next;
  }
  return out;
}

/** `merged_into` edges forward from `start`, in order, stopping at the end of the chain or a cycle. */
function successorsOf(start: LineageNodeDto, nodes: Map<string, LineageNodeDto>, already: ReadonlySet<string>): LineageNodeDto[] {
  const out: LineageNodeDto[] = [];
  const seen = new Set<string>([start.nodeId, ...already]);
  let cur: LineageNodeDto | undefined = start;
  while (cur?.mergedInto) {
    const next = nodes.get(cur.mergedInto);
    if (!next || seen.has(next.nodeId)) break;
    seen.add(next.nodeId);
    out.push(next);
    cur = next;
  }
  return out;
}

function splitEdge(child: LineageNodeDto): string {
  return child.bornKind === "split" ? "split into" : child.bornKind === "move" ? "moved to" : "became";
}

/**
 * Build the panel's model from `lineage_for_node`'s answer and whether a model is configured. Pure and total: any
 * answer, including an empty one, yields a model whose `state` is one of the four.
 */
export function buildGhostModel(dto: LineageForNodeDto, ai: AiState): GhostModel {
  const nodes = byId(dto.nodes);
  const subject = nodes.get(dto.nodeId) ?? null;

  const chain: ChainLink[] = [];
  if (subject) {
    const ancestors = ancestorsOf(subject, nodes).reverse(); // oldest first
    // A paragraph appears once: bad data with a cycle (A split from B, B merged into A) must not list it twice.
    const successors = successorsOf(subject, nodes, new Set(ancestors.map((n) => n.nodeId)));
    const line = [...ancestors, subject, ...successors];
    const seenInChain = new Set(line.map((n) => n.nodeId));
    line.forEach((n, i) => {
      const prev = i > 0 ? line[i - 1]! : null;
      let edge: string | null = null;
      if (prev) edge = prev.mergedInto === n.nodeId ? "merged into" : n.parentId === prev.nodeId ? splitEdge(n) : "became";
      const role: ChainRole = n.nodeId === subject.nodeId ? "this" : i < ancestors.length ? "ancestor" : "successor";
      chain.push({ nodeId: n.nodeId, role, witness: n.witness, node: n, edge });
    });
    // Paragraphs that were merged INTO any member of the line (and are not on it) are part of what the survivor is.
    for (const n of dto.nodes) {
      if (seenInChain.has(n.nodeId) || !n.mergedInto || !seenInChain.has(n.mergedInto)) continue;
      chain.push({ nodeId: n.nodeId, role: "absorbed", witness: n.witness, node: n, edge: "merged into" });
    }
  }
  const onLine = new Set(chain.filter((l) => l.role !== "absorbed").map((l) => l.nodeId));
  const ancestorIds = new Set(chain.filter((l) => l.role === "ancestor").map((l) => l.nodeId));
  const successorIds = new Set(chain.filter((l) => l.role === "successor").map((l) => l.nodeId));

  const entries: GhostEntry[] = dto.lineage.map((row) => {
    const node = nodes.get(row.nodeId) ?? null;
    const own = row.nodeId === dto.nodeId;
    let relation: GhostEntry["relation"] = "related";
    if (own) relation = "this";
    else if (ancestorIds.has(row.nodeId)) relation = subject?.bornKind === "move" ? "moved_from" : "split_from";
    else if (successorIds.has(row.nodeId)) relation = "became";
    else if (node && !onLine.has(row.nodeId)) relation = "absorbed";
    return { row, own, relation, node };
  });

  const ownCount = entries.filter((e) => e.own).length;
  let state: GhostState;
  if (entries.length === 0) {
    state = ai === "not_configured" ? { kind: "no_ai" } : { kind: "no_history" };
  } else if (ownCount === 0 && subject?.splitFrom) {
    state = { kind: "split_from", parentId: subject.splitFrom };
  } else {
    state = { kind: "history" };
  }

  return { nodeId: dto.nodeId, state, subject, textGone: subject !== null && subject.witness !== "alive", chain, entries };
}

// ---------------------------------------------------------------------------------------------------------------------
// naming a paragraph for a human

const SNIPPET_CHARS = 48;

/** One line of text with runs of whitespace collapsed and a trailing ellipsis if it was cut. */
export function snippet(text: string, max: number = SNIPPET_CHARS): string {
  const one = text.replace(/\s+/g, " ").trim();
  return one.length <= max ? one : one.slice(0, max - 1).trimEnd() + "…";
}

/**
 * A human name for a paragraph: a snippet of its latest RECORDED text (the extractor's `after_state`), else the tail of
 * its id. The snippet is the record of what the paragraph said at some point, never claimed to be its current text.
 */
export function paragraphName(nodeId: string, lineage: readonly LineageRowDto[]): string {
  let latest: LineageRowDto | null = null;
  for (const r of lineage) if (r.nodeId === nodeId && (latest === null || r.txRange[1] >= latest.txRange[1])) latest = r;
  const text = latest ? snippet(latest.afterState || latest.beforeState) : "";
  return text.length > 0 ? `“${text}”` : `¶ …${nodeId.slice(-4)}`;
}
