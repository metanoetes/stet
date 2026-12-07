// The margin's view-model (Phase 4 slice A). Pure: rows + a document in, cards out. No DOM, no Tauri, no clock.
//
// Everything the card shows about *state* is decided here, so it is tested without React:
//
//   - staleness is COMPUTED from the live document every time (`proposalState`), never read from a row;
//   - which controls a card carries is a function of its state: a fresh proposal has Accept / Modify / Dismiss, a stale
//     one has exactly one control (Recompute), a resolved or superseded one has none, and in replay nothing has any;
//   - where a card lands is resolved through the document's own anchors (`resolveHome`): a paragraph that was merged
//     away takes its card to the survivor, a deleted one says so, and nothing is silently re-anchored.
import * as A from "@automerge/automerge/slim";
import { paraEntriesOf } from "../core/events/derive";
import { resolveHome } from "../core/proposals/home";
import { proposalState } from "../core/proposals/state";
import type { ProposalDto, ProposalState, RecipeName, ThreadDto } from "../core/proposals/state";
import { plainAnchors } from "../core/schema/doc";
import type { StetDoc } from "../core/schema/doc";
import { buildThreadTree } from "../core/proposals/thread";
import type { ThreadTree } from "../core/proposals/thread";

export type ControlId = "accept" | "modify" | "dismiss" | "recompute" | "mute" | "reply" | "resolve" | "reopen" | "move";

export interface CardAnchor {
  /** `live`: on a paragraph now. `deleted`: its paragraph is gone. `unknown`: the document has no such paragraph. */
  status: "live" | "deleted" | "unknown";
  /** The paragraph the card sits on (the survivor after a merge), when live. */
  nodeId: string | null;
  /** 1-based position among the live paragraphs, when live. */
  paraNumber: number | null;
  /** The paragraph's text NOW, when live. */
  text: string | null;
  start: number | null;
  end: number | null;
  /** True when the card followed a merge to a different paragraph than it was created on. */
  followedMerge: boolean;
  /** One honest sentence when the card is not simply on its own paragraph; null otherwise. */
  note: string | null;
}

interface CardBase {
  key: string;
  anchor: CardAnchor;
  /** Hidden unless the author asks for history: resolved, superseded or resolved-thread cards. */
  history: boolean;
  controls: readonly ControlId[];
  createdMs: number;
}

export interface ProposalCard extends CardBase {
  kind: "proposal";
  dto: ProposalDto;
  state: ProposalState;
  /** The proposal that replaced this one (a recompute), when it has been replaced. */
  supersededBy: string | null;
  /** The margin agent wrote a COMMENT (slice B): words with nothing to apply, so it is never stale and has one resolution. */
  isComment: boolean;
  /** This card's recipe is muted for the document this session (the mute control is then not offered). */
  recipeMuted: boolean;
}

export interface ThreadCard extends CardBase {
  kind: "thread";
  dto: ThreadDto;
  /** The two-level tree (`docs/thread-dag.md` §4): what the card draws, built from `dto.edges`. */
  tree: ThreadTree;
}

export type MarginCard = ProposalCard | ThreadCard;

export interface MarginModel {
  cards: MarginCard[];
  /** Cards left out because they are history and history is not shown. */
  hiddenCount: number;
  /** Every card there is, shown or not. 0 = the empty state. */
  total: number;
}

export interface MarginInput {
  proposals: readonly ProposalDto[];
  threads: readonly ThreadDto[];
  /** The FRONTIER document (not a replayed one): staleness is always against what is true now. */
  doc: A.Doc<StetDoc>;
  /** The editor is replaying history: the margin may be read, never acted on. */
  readOnly: boolean;
  showHistory: boolean;
  /** The paragraph the author's cursor is in; enables "move here" on a thread that sits elsewhere. */
  cursorNodeId?: string | null;
  /** Recipes the author muted for this document this session (Rust's session view). */
  mutedRecipes?: readonly RecipeName[];
}

function anchorFor(
  originalNodeId: string,
  anchors: ReturnType<typeof plainAnchors>,
  paras: ReturnType<typeof paraEntriesOf>,
  body: string,
): CardAnchor {
  const home = resolveHome(originalNodeId, anchors, new Set(paras.map((p) => p.id)));
  if (home.status === "live") {
    const i = paras.findIndex((p) => p.id === home.nodeId);
    const p = paras[i]!;
    const followedMerge = home.nodeId !== originalNodeId;
    return {
      status: "live",
      nodeId: home.nodeId,
      paraNumber: i + 1,
      text: body.slice(p.start, p.end),
      start: p.start,
      end: p.end,
      followedMerge,
      note: followedMerge ? `Its paragraph was merged into ¶${i + 1}; the note followed it.` : null,
    };
  }
  return {
    status: home.status,
    nodeId: null,
    paraNumber: null,
    text: null,
    start: null,
    end: null,
    followedMerge: false,
    note: home.status === "deleted" ? "The paragraph this was about has been deleted." : "This paragraph is no longer in the document.",
  };
}

export function buildMargin(input: MarginInput): MarginModel {
  const { doc } = input;
  const body = typeof doc.body === "string" ? doc.body : "";
  const heads = [...A.getHeads(doc)];
  const paras = paraEntriesOf(doc);
  const anchors = plainAnchors(doc);
  const cards: MarginCard[] = [];

  for (const p of input.proposals) {
    const anchor = anchorFor(p.nodeId, anchors, paras, body);
    // The node's text for staleness is the ORIGINAL node's: if it was merged away it is no longer that paragraph.
    const original = paras.find((e) => e.id === p.nodeId);
    const nodeText = original ? body.slice(original.start, original.end) : null;
    // A comment has no text to apply, so it cannot go stale: there is nothing for the document to have outrun. Its only
    // resolution is Dismiss (Rust refuses Accept and Modify on it in the writer's transaction).
    const isComment = p.kind === "comment";
    const state: ProposalState = isComment
      ? p.resolution === "dismissed"
        ? { kind: "dismissed" }
        : { kind: "pending" }
      : proposalState(p, heads, nodeText);
    const superseded = p.supersededBy !== null && p.resolution === null;
    const resolved = state.kind === "accepted" || state.kind === "modified" || state.kind === "dismissed";
    const recipeMuted = p.trigger !== null && (input.mutedRecipes ?? []).includes(p.trigger.recipe);
    let controls: ControlId[] = [];
    if (!input.readOnly && !superseded) {
      if (state.kind === "pending") controls = isComment ? ["dismiss"] : ["accept", "modify", "dismiss"];
      else if (state.kind === "stale") controls = ["recompute"];
      // One click to quiet the recipe that fired this card, on any unresolved card that names one.
      if (p.trigger !== null && !recipeMuted && !resolved) controls.push("mute");
    }
    cards.push({
      kind: "proposal",
      key: p.proposalId,
      dto: p,
      state,
      supersededBy: p.supersededBy,
      isComment,
      recipeMuted,
      anchor,
      history: resolved || superseded,
      controls,
      createdMs: p.createdMs,
    });
  }

  for (const t of input.threads) {
    const anchor = anchorFor(t.nodeId, anchors, paras, body);
    const open = t.status === "open";
    let controls: ControlId[] = [];
    if (!input.readOnly) {
      controls = open ? ["reply", "resolve"] : ["reopen"];
      if (open && input.cursorNodeId && anchor.nodeId !== input.cursorNodeId && paras.some((e) => e.id === input.cursorNodeId)) controls.push("move");
    }
    cards.push({ kind: "thread", key: t.threadId, dto: t, tree: buildThreadTree(t.messages, t.edges), anchor, history: !open, controls, createdMs: t.createdMs });
  }

  const visible = cards.filter((c) => input.showHistory || !c.history);
  visible.sort((a, b) => {
    const pa = a.anchor.start ?? Number.POSITIVE_INFINITY;
    const pb = b.anchor.start ?? Number.POSITIVE_INFINITY;
    return pa - pb || a.createdMs - b.createdMs || (a.key < b.key ? -1 : 1);
  });
  return { cards: visible, hiddenCount: cards.length - visible.length, total: cards.length };
}
