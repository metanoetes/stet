import { useEffect, useState } from "react";
import {
  aiStateOf,
  buildGhostModel,
  classificationGlyph,
  classificationLabel,
  involvementSentence,
  paragraphName,
} from "../core/lineage/ghost";
import type { AiState, ChainLink, GhostEntry, GhostModel, LineageForNodeDto } from "../core/lineage/ghost";
import type { Storage } from "../storage/port";

/**
 * Ghost View reads two things and nothing else: a paragraph's lineage and whether a model is configured. The type is
 * the read-only guarantee: this component is handed no way to append a change, an event, or a setting.
 */
export type GhostReader = Pick<Storage, "lineageForNode" | "modelConfigs">;

export interface GhostViewProps {
  docId: string;
  nodeId: string;
  /** Opened from a timeline milestone: page to this entry first. Otherwise the latest entry is shown. */
  focusLineageId?: string | null;
  reader: GhostReader;
  /**
   * The paragraph's text in the LIVE document: a string when it is alive there, `null` when it is not (gone, or not
   * found). `undefined`: the host did not say, and no "now" text is shown. It is never filled in from lineage.
   */
  nowText?: string | null;
  onClose: () => void;
  /** A chain link was chosen: show that paragraph instead. Absent: links are plain text. */
  onOpenNode?: (nodeId: string) => void;
}

type Load =
  | { status: "loading" }
  | { status: "error"; message: string }
  | { status: "ready"; dto: LineageForNodeDto; ai: AiState; model: GhostModel };

function messageOf(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** The copy for each way Ghost View can have nothing (or little) of its own to show. Exported for the tests. */
export const GHOST_COPY = {
  noHistory:
    "No history yet for this paragraph. Nothing has been recorded about it: the lineage layer has not analysed your edits to it.",
  noAi:
    "No AI configured, so there is no history to show. The lineage layer reads your edit bursts with a model you choose, and none is switched on in Settings. Your edits are still recorded in full, and the timeline still replays them.",
  splitFrom: (parent: string) =>
    `This paragraph was created by a split from ${parent}. It has no history of its own yet; the history below is its parent’s.`,
} as const;

export function GhostView({ docId, nodeId, focusLineageId = null, reader, nowText, onClose, onOpenNode }: GhostViewProps) {
  const [load, setLoad] = useState<Load>({ status: "loading" });
  const [picked, setPicked] = useState<number | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoad({ status: "loading" });
    setPicked(null);
    (async () => {
      const [dto, configs] = await Promise.all([
        reader.lineageForNode(docId, nodeId),
        // A Settings read that fails is "unknown", not "not configured": we do not claim what we could not check.
        reader.modelConfigs().then(
          (c) => c,
          () => null,
        ),
      ]);
      if (cancelled) return;
      const ai = aiStateOf(configs);
      setLoad({ status: "ready", dto, ai, model: buildGhostModel(dto, ai) });
    })().catch((e: unknown) => {
      if (!cancelled) setLoad({ status: "error", message: messageOf(e) });
    });
    return () => {
      cancelled = true;
    };
  }, [reader, docId, nodeId]);

  const model = load.status === "ready" ? load.model : null;
  const entries = model?.entries ?? [];
  const focusIdx = focusLineageId ? entries.findIndex((e) => e.row.lineageId === focusLineageId) : -1;
  const idx = entries.length === 0 ? -1 : Math.min(picked ?? (focusIdx >= 0 ? focusIdx : entries.length - 1), entries.length - 1);

  return (
    <aside
      className="ghost-view"
      data-testid="ghost-view"
      data-node-id={nodeId}
      data-state={load.status === "ready" ? load.model.state.kind : load.status}
      aria-label="Ghost View"
      onKeyDown={(e) => {
        if (e.key === "Escape") onClose();
      }}
    >
      <header className="ghost-header">
        <h2>Ghost View</h2>
        <button type="button" data-testid="ghost-close" onClick={onClose}>
          Close
        </button>
      </header>

      {load.status === "loading" ? (
        <p className="ghost-note" data-testid="ghost-loading">
          Reading this paragraph’s history…
        </p>
      ) : null}

      {load.status === "error" ? (
        <p className="ghost-note ghost-error" role="alert" data-testid="ghost-error">
          Couldn’t read this paragraph’s history: {load.message}
        </p>
      ) : null}

      {load.status === "ready" ? (
        <Ready
          dto={load.dto}
          model={load.model}
          idx={idx}
          onPage={setPicked}
          nowText={nowText}
          {...(onOpenNode ? { onOpenNode } : {})}
        />
      ) : null}
    </aside>
  );
}

function Ready({
  dto,
  model,
  idx,
  onPage,
  nowText,
  onOpenNode,
}: {
  dto: LineageForNodeDto;
  model: GhostModel;
  idx: number;
  onPage: (i: number) => void;
  nowText: string | null | undefined;
  onOpenNode?: (nodeId: string) => void;
}) {
  const name = (id: string) => paragraphName(id, dto.lineage);
  const { state, subject } = model;
  const entry = idx >= 0 ? model.entries[idx] : undefined;

  return (
    <>
      <h3 className="ghost-subject" data-testid="ghost-subject">
        {name(dto.nodeId)}
      </h3>

      {model.textGone && subject ? (
        <p className="ghost-note ghost-gone" data-testid="ghost-text-gone">
          {subject.witness === "merged_into" && subject.mergedInto
            ? `This paragraph was merged into ${name(subject.mergedInto)}${subject.endTx !== null ? ` at tx #${subject.endTx}` : ""}. Its text is gone as its own paragraph; ${name(subject.mergedInto)} is a different paragraph, so what it says now is not this paragraph’s text. What follows is the recorded history of what this one said.`
            : `This paragraph was deleted${subject.endTx !== null ? ` at tx #${subject.endTx}` : ""}. Its text is gone. What follows is the recorded history of what it said, not text that exists now.`}
        </p>
      ) : null}

      {model.chain.length > 1 ? <Chain links={model.chain} name={name} {...(onOpenNode ? { onOpenNode } : {})} /> : null}

      {state.kind === "no_ai" ? (
        <p className="ghost-note ghost-empty" data-testid="ghost-empty-no-ai">
          {GHOST_COPY.noAi}
        </p>
      ) : null}
      {state.kind === "no_history" ? (
        <p className="ghost-note ghost-empty" data-testid="ghost-empty-no-history">
          {GHOST_COPY.noHistory}
        </p>
      ) : null}
      {state.kind === "split_from" ? (
        <p className="ghost-note ghost-split" data-testid="ghost-split-from">
          {GHOST_COPY.splitFrom(name(state.parentId))}
        </p>
      ) : null}

      {entry ? (
        <Page entry={entry} index={idx} total={model.entries.length} onPage={onPage} name={name} />
      ) : null}

      {nowText !== undefined && !model.textGone ? (
        <section className="ghost-now" data-testid="ghost-now" aria-label="What it says now">
          <h4>Now, in the live document</h4>
          {nowText === null ? <p className="ghost-note">This paragraph is not in the live document.</p> : <blockquote>{nowText}</blockquote>}
        </section>
      ) : null}
    </>
  );
}

function witnessWords(l: ChainLink, name: (id: string) => string): string {
  const n = l.node;
  if (n.witness === "alive") return "alive";
  if (n.witness === "merged_into") return `merged into ${n.mergedInto ? name(n.mergedInto) : "another paragraph"}${n.endTx !== null ? `, tx #${n.endTx}` : ""}`;
  return `deleted${n.endTx !== null ? `, tx #${n.endTx}` : ""}`;
}

/** "What became what": ancestors, this paragraph, then what it became, one line, each with what happened to it. */
function Chain({ links, name, onOpenNode }: { links: readonly ChainLink[]; name: (id: string) => string; onOpenNode?: (id: string) => void }) {
  return (
    <section className="ghost-chain" data-testid="ghost-chain" aria-label="What became what">
      <h4>What became what</h4>
      <ol>
        {links.map((l) => (
          <li key={l.nodeId} data-testid={`ghost-chain-${l.nodeId}`} data-role={l.role} data-witness={l.witness}>
            {l.edge ? <span className="chain-edge">{l.edge} </span> : null}
            {l.role === "this" ? (
              <strong>{name(l.nodeId)} (this paragraph)</strong>
            ) : onOpenNode ? (
              <button type="button" className="chain-link" onClick={() => onOpenNode(l.nodeId)}>
                {name(l.nodeId)}
              </button>
            ) : (
              <span>{name(l.nodeId)}</span>
            )}
            <span className="chain-witness" data-testid={`ghost-witness-${l.nodeId}`}>
              {" "}
              — {witnessWords(l, name)}
            </span>
          </li>
        ))}
      </ol>
    </section>
  );
}

const RELATION_WORDS: Record<GhostEntry["relation"], (name: string) => string> = {
  this: () => "This paragraph",
  split_from: (n) => `The paragraph this was split from, ${n}`,
  moved_from: (n) => `The paragraph this was moved from, ${n}`,
  became: (n) => `What this paragraph became, ${n}`,
  absorbed: (n) => `A paragraph merged into the same survivor, ${n}`,
  related: (n) => `A related paragraph, ${n}`,
};

function Page({
  entry,
  index,
  total,
  onPage,
  name,
}: {
  entry: GhostEntry;
  index: number;
  total: number;
  onPage: (i: number) => void;
  name: (id: string) => string;
}) {
  const r = entry.row;
  const involvement = involvementSentence(r.aiInvolvement);
  return (
    <section className="ghost-entry" data-testid="ghost-entry" data-lineage-id={r.lineageId} data-classification={r.classification} aria-label="Lineage entry">
      <div className="ghost-pager">
        <button type="button" data-testid="ghost-prev" disabled={index <= 0} onClick={() => onPage(index - 1)}>
          ← Earlier
        </button>
        <span data-testid="ghost-page">
          Entry {index + 1} of {total}
        </span>
        <button type="button" data-testid="ghost-next" disabled={index >= total - 1} onClick={() => onPage(index + 1)}>
          Later →
        </button>
      </div>

      <p className="ghost-class" data-testid="ghost-classification">
        <span className="ghost-glyph" aria-hidden="true">
          {classificationGlyph(r.classification)}
        </span>{" "}
        {classificationLabel(r.classification)} · tx #{r.txRange[0]}–#{r.txRange[1]}
      </p>
      <p className="ghost-relation" data-testid="ghost-relation">
        {RELATION_WORDS[entry.relation](name(r.nodeId))}
      </p>

      <h4>Before</h4>
      <blockquote data-testid="ghost-before">{r.beforeState}</blockquote>
      <h4>After</h4>
      <blockquote data-testid="ghost-after">{r.afterState}</blockquote>
      <h4>Inferred intent</h4>
      <p data-testid="ghost-intent">{r.inferredIntent}</p>
      {involvement ? <p data-testid="ghost-involvement">{involvement}</p> : null}
      <p className="ghost-provenance">Inferred by {r.modelId}. A model’s reading of your edits, not a record of what you meant.</p>
    </section>
  );
}
