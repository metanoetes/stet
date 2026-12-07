// The Author Taste Profile, assembled for a prompt (docs/taste-profile.md §6). Pure: no clock, no randomness, no I/O.
//
// This mirrors Rust's `core::taste::synthesize`; the two are held together by the shared cases in
// `contract/fixtures/taste/compose_cases.json`, which both test suites replay. The decisions the spec leaves open are
// written down once, in `src-tauri/src/core/taste.rs`, and are the same here:
//
//   * order: pinned, then active by weight desc (ties: oldest, then lowest id), then rules by priority desc (ties:
//     oldest, then lowest id). §6 gives exactly that order; §2's prose says rules "outrank" traits, which no order
//     can express, so §6 wins.
//   * a trait is in force iff it is in the document's view, `observedMs > watermark(scope)` and it is not muted.
//   * rules are not subject to a reset (author-written, never inferred). A rule is live unless `retiredMs <= nowMs`
//     (§3 writes `retired_ms > reset_at`, which would keep a *retired* rule alive; `nowMs` is what the parameter is for).
//   * `negative` ignores every watermark: a reset forgets what was inferred, not what the author refused.
//   * the cap (40 traits) drops the oldest `active` first and never a pinned trait; rules are never dropped.
//
// What the "monotone under reset" invariant really says, because the spec's one-liner is not literally true with a
// cap: raising a watermark can only shrink the set of traits IN FORCE (`traitsInForce`, tested strictly), `negative`
// is untouched by it, and `positive.length + omitted` can only shrink. `positive` itself shrinks as a set whenever
// nothing is being capped; under the cap a reset can free a slot (e.g. it retires an old pinned trait) that an
// older, previously omitted trait then fills. That is the cap doing its job, and `omitted` says so.

export type TasteScope = "global" | "document";
export type DocTasteScope = "global" | "document_only" | "excluded";
export type TraitState = "active" | "pinned" | "muted";

/** The pointers a trait cites (Rust `Evidence`). Carried through, never read or rewritten here. */
export interface TraitEvidence {
  lineageIds: string[];
  txRanges: [number, number][];
}

export interface TasteTrait {
  traitId: number;
  scope: TasteScope;
  /** The owning document for a `document` trait, else null. */
  docId: string | null;
  statement: string;
  evidence: TraitEvidence;
  observedMs: number;
  weight: number;
  state: TraitState;
  stateMs: number | null;
}

export interface TasteRule {
  ruleId: number;
  scope: TasteScope;
  docId: string | null;
  text: string;
  priority: number;
  createdMs: number;
  retiredMs: number | null;
}

export interface TasteSettings {
  /** The document whose profile this is. Null: only global traits can be in view. */
  docId: string | null;
  /** `taste_settings` global `reset_at_ms`; null = never reset. */
  globalResetAt: number | null;
  /** `taste_settings` document `reset_at_ms` for `docId`; null = never reset. */
  docResetAt: number | null;
}

export interface TasteContext {
  /** Pinned, then active (by weight), then rules by priority. Never contains a muted statement. */
  positive: string[];
  /** Muted statements as `do not conclude: ...`. For the Layer 3 extractor only; the Main Agent never receives these. */
  negative: string[];
  /** Traits in force that the cap dropped. Never a pinned trait, never a rule. */
  omitted: number;
}

export const MAX_TRAITS = 40;
export const MAX_RULES = 40;
export const NEGATIVE_PREFIX = "do not conclude: ";

/** Does an item of `scope` (owned by `docId` if document-scoped) belong to this document's profile? (§4) */
function inView(settings: TasteSettings, scopeOfDoc: DocTasteScope, scope: TasteScope, docId: string | null): boolean {
  if (scopeOfDoc === "excluded") return false;
  if (scope === "global") return scopeOfDoc === "global";
  return docId !== null && docId === settings.docId;
}

function watermark(settings: TasteSettings, scope: TasteScope): number | null {
  return scope === "global" ? settings.globalResetAt : settings.docResetAt;
}

const cmp = (a: number, b: number): number => (a < b ? -1 : a > b ? 1 : 0);

/** Pinned, weight desc, oldest, id: a total order, so the output never depends on the order rows arrive in. */
function contextOrder(a: TasteTrait, b: TasteTrait): number {
  return (
    cmp(b.state === "pinned" ? 1 : 0, a.state === "pinned" ? 1 : 0) ||
    cmp(b.weight, a.weight) ||
    cmp(a.observedMs, b.observedMs) ||
    cmp(a.traitId, b.traitId)
  );
}

/** Which `active` trait the cap drops first: the oldest, then the lighter, then the lower id. */
function dropOrder(a: TasteTrait, b: TasteTrait): number {
  return cmp(a.observedMs, b.observedMs) || cmp(a.weight, b.weight) || cmp(a.traitId, b.traitId);
}

/**
 * The traits in force (§3): in view, observed strictly after their scope's watermark, and not muted. Before the cap.
 * Returned in the order they were given.
 */
export function traitsInForce(settings: TasteSettings, traits: readonly TasteTrait[], scopeOfDoc: DocTasteScope): TasteTrait[] {
  return traits.filter((t) => {
    if (t.state === "muted" || !inView(settings, scopeOfDoc, t.scope, t.docId)) return false;
    const w = watermark(settings, t.scope);
    return w === null || t.observedMs > w;
  });
}

/**
 * The text a model is told about this author for a document. Pure and total: the same arguments always give the same
 * strings, in the same order, whatever order the rows arrive in. `nowMs` is a parameter (there is no clock in here).
 */
export function composeTasteContext(
  settings: TasteSettings,
  traits: readonly TasteTrait[],
  rules: readonly TasteRule[],
  scopeOfDoc: DocTasteScope,
  nowMs: number,
): TasteContext {
  const negative = traits
    .filter((t) => t.state === "muted" && inView(settings, scopeOfDoc, t.scope, t.docId))
    .sort((a, b) => cmp(a.traitId, b.traitId))
    .map((t) => NEGATIVE_PREFIX + t.statement);

  const force = traitsInForce(settings, traits, scopeOfDoc);
  const pinned = force.filter((t) => t.state === "pinned");
  let active = force.filter((t) => t.state !== "pinned");

  // Overflow drops the oldest `active` first, never a pinned trait.
  const room = Math.max(0, MAX_TRAITS - pinned.length);
  let omitted = 0;
  if (active.length > room) {
    omitted = active.length - room;
    active = [...active].sort(dropOrder).slice(omitted);
  }
  const kept = [...pinned, ...active].sort(contextOrder);

  const liveRules = rules
    .filter((r) => inView(settings, scopeOfDoc, r.scope, r.docId) && (r.retiredMs === null || r.retiredMs > nowMs))
    .sort((a, b) => cmp(b.priority, a.priority) || cmp(a.createdMs, b.createdMs) || cmp(a.ruleId, b.ruleId));

  return { positive: [...kept.map((t) => t.statement), ...liveRules.map((r) => r.text)], negative, omitted };
}

/**
 * A trait with its state changed, everything else (evidence included) carried over untouched. `active` clears
 * `stateMs`, as the schema's `CHECK ((state = 'active') = (state_ms IS NULL))` requires. This is what muting does to a
 * row: it moves a statement between lists and never touches the evidence behind it.
 */
export function withTraitState(t: TasteTrait, state: TraitState, nowMs: number): TasteTrait {
  return { ...t, state, stateMs: state === "active" ? null : nowMs };
}
