/**
 * The margin (Phase 4 slice A): one column, one card per thread or proposal, each tied to its paragraph.
 *
 * What a card may do is decided in `margin.ts` (a pure function of the row and the live document); this file only draws
 * it. The rules the drawing must not break:
 *   - a STALE proposal shows the word "stale", why, and exactly ONE control: Recompute. No Accept, no Modify, no Dismiss.
 *   - nothing is applied from here: every handler is the pane's, and the pane applies through the editor (one Automerge
 *     change, check and write in the same callback). A handler that cannot do it answers a sentence, which is shown.
 *   - replaying history is read-only: no card has a control and the compose box is disabled, with the reason said.
 *   - the margin never takes focus on its own. Buttons swallow `mousedown` so a click does not blur the editor; only a
 *     text field the author clicks into (Modify, reply, compose) holds focus, and nothing here calls `.focus()`.
 */
import { useState } from "react";
import type { ReactNode } from "react";
import { RECIPE_LABEL, RECIPE_NOTICED, triggerLine } from "../core/agent/modes";
import { diffWords } from "../core/proposals/diff";
import type { DiffPart } from "../core/proposals/diff";
import { STALE_COPY } from "../core/proposals/state";
import type { ThreadNode } from "../core/proposals/thread";
import type { MarginCard, MarginModel, ProposalCard, ThreadCard } from "./marginModel";

/** A handler answers `null` when it worked, or one sentence saying why not (shown on the card). */
export type Outcome = Promise<string | null>;

export interface MarginHandlers {
  onAccept(c: ProposalCard): Outcome;
  onModify(c: ProposalCard, finalText: string): Outcome;
  onDismiss(c: ProposalCard): Outcome;
  onRecompute(c: ProposalCard): Outcome;
  /** Mute the recipe that fired this card for this document, for this session: one click, in every mode. */
  onMuteRecipe(c: ProposalCard): Outcome;
  onReply(c: ThreadCard, body: string, parentMsgId?: string | null): Outcome;
  onThreadStatus(c: ThreadCard, status: "open" | "resolved"): Outcome;
  onMove(c: ThreadCard): Outcome;
  onComment(body: string): Outcome;
  onAsk(instruction: string): Outcome;
  /** The paragraph a hovered / focused card is about, or null when it is left. */
  onFocusNode(nodeId: string | null): void;
}

export interface MarginProps {
  model: MarginModel;
  readOnly: boolean;
  showHistory: boolean;
  onToggleHistory(): void;
  /** The paragraph the author's cursor is in: where "Comment" and "Ask" land. */
  cursor: { nodeId: string; paraNumber: number } | null;
  /** Why nothing can be written here at all (the browser has no store), or null. */
  unavailable: string | null;
  handlers: MarginHandlers;
  /** The mode bar (slice B), drawn at the top of the margin so the mode sits beside the cards it produces. */
  modeBar?: ReactNode;
}

export const MARGIN_COPY = {
  empty: "No notes yet.",
  emptyHint: "Comment on a paragraph, or ask the writing agent for an edit. Nothing here changes your text until you accept it.",
  noOpen: "No open notes.",
  replay: "Replaying history: the margin is read-only.",
  stale: "stale",
  replaced: "Replaced by a newer proposal",
  blankLine: "A proposal is one paragraph: no blank lines.",
  empty_text: "The paragraph cannot be empty.",
  same_as_proposed: "Change the text to modify it. To use it as written, accept it.",
} as const;

const snippet = (s: string, n = 140) => (s.length > n ? `${s.slice(0, n).trimEnd()}…` : s);

/** The words for a card's state. The state is computed, so the word is too. */
function stateLabel(c: ProposalCard): string {
  if (c.supersededBy && c.state.kind !== "accepted" && c.state.kind !== "modified" && c.state.kind !== "dismissed") return MARGIN_COPY.replaced;
  switch (c.state.kind) {
    case "pending":
      return c.isComment ? "Note" : "Proposed edit";
    case "stale":
      return MARGIN_COPY.stale;
    case "accepted":
      return "Accepted as proposed";
    case "modified":
      return "Accepted after you rewrote it";
    case "dismissed":
      return "Dismissed";
  }
}

function Diff({ parts, label }: { parts: readonly DiffPart[]; label: string }) {
  return (
    <p className="margin-diff" aria-label={label} data-testid="margin-diff">
      {parts.map((p, i) =>
        p.kind === "ins" ? (
          <ins key={i}>{p.text}</ins>
        ) : p.kind === "del" ? (
          <del key={i}>{p.text}</del>
        ) : (
          <span key={i}>{p.text}</span>
        ),
      )}
    </p>
  );
}

/** Buttons must not blur the editor: a click on a margin control leaves the cursor where it was. */
const keepFocus = (e: { preventDefault(): void }) => e.preventDefault();

function Btn(props: { id: string; label: string; onClick(): void; disabled?: boolean; primary?: boolean }) {
  return (
    <button
      type="button"
      data-testid={`margin-${props.id}`}
      className={props.primary ? "is-primary" : undefined}
      disabled={props.disabled}
      onMouseDown={keepFocus}
      onClick={props.onClick}
    >
      {props.label}
    </button>
  );
}

/** Run a handler, show its sentence if it fails, and keep the card from double-firing meanwhile. */
function useAction() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async (f: () => Outcome): Promise<boolean> => {
    setBusy(true);
    setError(null);
    try {
      const out = await f();
      setError(out);
      return out === null;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      setBusy(false);
    }
  };
  return { busy, error, run };
}

function validateDraft(draft: string, proposed: string): string | null {
  if (draft.trim() === "") return MARGIN_COPY.empty_text;
  if (draft.split("\n").some((l) => l.trim() === "")) return MARGIN_COPY.blankLine;
  if (draft === proposed) return MARGIN_COPY.same_as_proposed;
  return null;
}

/**
 * What an agent-initiated card says about itself (docs/active-mode.md §6): the recipe and the row that fired it, what that
 * recipe noticed, and the one-line reason it thinks this helps. The mute control lives with the card, not in a settings page.
 */
function AgentCardNote({ c }: { c: ProposalCard }) {
  const t = c.dto.trigger;
  if (!t) return null;
  return (
    <div className="margin-agent" data-testid="margin-agent">
      <p className="margin-trigger" data-testid="margin-trigger">
        {triggerLine(t, c.anchor.paraNumber)}
      </p>
      <p className="margin-noticed" data-testid="margin-noticed">
        {RECIPE_NOTICED[t.recipe]}
      </p>
      {c.dto.rationale ? (
        <p className="margin-rationale" data-testid="margin-rationale">
          {c.dto.rationale}
        </p>
      ) : null}
      {c.recipeMuted ? (
        <p className="margin-hint" data-testid="margin-muted-note">
          {RECIPE_LABEL[t.recipe]} is muted for this document this session.
        </p>
      ) : null}
    </div>
  );
}

function ProposalBody({ c, handlers }: { c: ProposalCard; handlers: MarginHandlers }) {
  const { busy, error, run } = useAction();
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(c.dto.proposedText);
  const stale = c.state.kind === "stale";
  const has = (id: string) => c.controls.includes(id as never);
  const problem = validateDraft(draft, c.dto.proposedText);
  const shown = editing ? draft : c.dto.proposedText;

  return (
    <>
      <p className="margin-state" data-testid="margin-state">
        {stateLabel(c)}
      </p>
      <AgentCardNote c={c} />
      {stale && c.state.kind === "stale" ? (
        <p className="margin-stale" data-testid="margin-stale-reason" role="status">
          {STALE_COPY[c.state.reason]}
        </p>
      ) : null}
      {c.isComment ? (
        // A comment is words, not a replacement: there is no diff to draw and nothing that could be applied.
        <p className="margin-comment" data-testid="margin-comment-body">
          {c.dto.proposedText}
        </p>
      ) : c.dto.resolution === "modified" && c.dto.finalText !== null ? (
        <>
          <Diff parts={diffWords(c.dto.beforeText, c.dto.proposedText)} label="What the writing agent proposed" />
          <Diff parts={diffWords(c.dto.proposedText, c.dto.finalText)} label="What you changed in it" />
        </>
      ) : (
        <Diff parts={diffWords(c.dto.beforeText, shown)} label={editing ? "Preview against the original paragraph" : "What the writing agent proposed"} />
      )}
      {editing ? (
        <div className="margin-edit">
          <textarea
            data-testid="margin-modify-text"
            aria-label="Edit the proposal before it is applied"
            value={draft}
            rows={4}
            onChange={(e) => setDraft(e.target.value)}
          />
          {problem ? (
            <p className="margin-hint" data-testid="margin-modify-problem">
              {problem}
            </p>
          ) : null}
          <div className="margin-actions">
            <Btn
              id="apply-modify"
              label="Apply my version"
              primary
              disabled={busy || problem !== null}
              onClick={() => void run(() => handlers.onModify(c, draft)).then((ok) => ok && setEditing(false))}
            />
            <Btn id="cancel-modify" label="Cancel" disabled={busy} onClick={() => setEditing(false)} />
          </div>
        </div>
      ) : (
        <div className="margin-actions">
          {has("accept") ? <Btn id="accept" label="Accept" primary disabled={busy} onClick={() => void run(() => handlers.onAccept(c))} /> : null}
          {has("modify") ? (
            <Btn
              id="modify"
              label="Modify"
              disabled={busy}
              onClick={() => {
                setDraft(c.dto.proposedText);
                setEditing(true);
              }}
            />
          ) : null}
          {has("dismiss") ? <Btn id="dismiss" label="Dismiss" disabled={busy} onClick={() => void run(() => handlers.onDismiss(c))} /> : null}
          {has("recompute") ? <Btn id="recompute" label="Recompute" primary disabled={busy} onClick={() => void run(() => handlers.onRecompute(c))} /> : null}
          {has("mute") && c.dto.trigger ? (
            <Btn id="mute" label={`Mute ${RECIPE_LABEL[c.dto.trigger.recipe]} here`} disabled={busy} onClick={() => void run(() => handlers.onMuteRecipe(c))} />
          ) : null}
        </div>
      )}
      {error ? (
        <p className="margin-error" role="alert" data-testid="margin-error">
          {error}
        </p>
      ) : null}
    </>
  );
}

/**
 * One message of a thread, drawn from the two-level tree (`docs/thread-dag.md` §4-5).
 *
 * Depth is 0 for a comment on the paragraph and 1 for a reply. Nothing renders below 1: the schema refuses a
 * third level and `buildThreadTree` reports such a row as an orphan instead of indenting it. `depth` is here so
 * the invariant is visible in the markup (`data-depth`), not so the component may recurse forever.
 */
function ThreadMessage({
  node,
  card,
  handlers,
  depth,
  collapsed,
  onToggle,
}: {
  node: ThreadNode;
  card: ThreadCard;
  handlers: MarginHandlers;
  depth: 0 | 1;
  collapsed: ReadonlySet<string>;
  onToggle(msgId: string): void;
}) {
  const { busy, error, run } = useAction();
  const [replying, setReplying] = useState(false);
  const [reply, setReply] = useState("");
  const has = (id: string) => card.controls.includes(id as never);
  const hidden = collapsed.has(node.msg.msgId);
  const canReply = depth === 0 && has("reply");

  return (
    <li className="margin-message" data-testid="margin-thread-node" data-msg-id={node.msg.msgId} data-depth={depth}>
      <div className="margin-message-head">
        {node.replies.length > 0 ? (
          <button
            type="button"
            className="margin-collapse"
            data-testid="margin-thread-collapse"
            aria-expanded={!hidden}
            aria-label={hidden ? "Show replies" : "Hide replies"}
            onMouseDown={keepFocus}
            onClick={() => onToggle(node.msg.msgId)}
          >
            {hidden ? "[+]" : "[−]"}
          </button>
        ) : null}
        <span className="margin-message-body">{node.msg.body}</span>
      </div>
      {node.mergedFrom.length > 0 ? (
        <span
          className="margin-merge-pill"
          data-testid="margin-merge-pill"
          title={node.mergedFrom.map((m) => snippet(m.body, 80)).join("  ·  ")}
        >
          merged from {node.mergedFrom.length} replies
        </span>
      ) : null}
      {node.links.map((l) => (
        <span key={`${l.kind}:${l.parent.msgId}`} className="margin-flair" data-testid="margin-flair" title={snippet(l.parent.body, 80)}>
          {l.kind}
        </span>
      ))}
      {canReply && !replying ? (
        <div className="margin-actions">
          <Btn id={`reply-to-${node.msg.msgId}`} label="Reply" disabled={busy} onClick={() => setReplying(true)} />
        </div>
      ) : null}
      {canReply && replying ? (
        <div className="margin-reply">
          <textarea
            data-testid="margin-reply-to-text"
            aria-label={`Reply to ${snippet(node.msg.body, 40)}`}
            rows={2}
            value={reply}
            onChange={(e) => setReply(e.target.value)}
          />
          <div className="margin-actions">
            <Btn
              id={`send-reply-${node.msg.msgId}`}
              label="Send reply"
              disabled={busy || reply.trim() === ""}
              onClick={() =>
                void run(() => handlers.onReply(card, reply, node.msg.msgId)).then((ok) => {
                  if (ok) {
                    setReply("");
                    setReplying(false);
                  }
                })
              }
            />
            <Btn id={`cancel-reply-${node.msg.msgId}`} label="Cancel" disabled={busy} onClick={() => setReplying(false)} />
          </div>
        </div>
      ) : null}
      {node.replies.length > 0 && !hidden ? (
        <ol className="margin-replies" data-testid="margin-thread-replies">
          {node.replies.map((r) => (
            <ThreadMessage key={r.msg.msgId} node={r} card={card} handlers={handlers} depth={1} collapsed={collapsed} onToggle={onToggle} />
          ))}
        </ol>
      ) : null}
      {error ? (
        <p className="margin-error" role="alert" data-testid="margin-error">
          {error}
        </p>
      ) : null}
    </li>
  );
}

function ThreadBody({ c, handlers }: { c: ThreadCard; handlers: MarginHandlers }) {
  const { busy, error, run } = useAction();
  const [reply, setReply] = useState("");
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(() => new Set());
  const has = (id: string) => c.controls.includes(id as never);
  const toggle = (msgId: string) =>
    setCollapsed((prev) => {
      const next = new Set(prev);
      if (next.has(msgId)) next.delete(msgId);
      else next.add(msgId);
      return next;
    });

  return (
    <>
      <ol className="margin-messages" data-testid="margin-thread-messages">
        {c.tree.roots.map((node) => (
          <ThreadMessage
            key={node.msg.msgId}
            node={node}
            card={c}
            handlers={handlers}
            depth={0}
            collapsed={collapsed}
            onToggle={toggle}
          />
        ))}
      </ol>
      {c.tree.orphans.length > 0 ? (
        <p className="margin-note" data-testid="margin-thread-orphans" role="status">
          {c.tree.orphans.length} comment{c.tree.orphans.length === 1 ? "" : "s"} could not be placed in this thread.
        </p>
      ) : null}
      {has("reply") ? (
        <div className="margin-reply">
          <textarea data-testid="margin-reply-text" aria-label="Reply" rows={2} value={reply} onChange={(e) => setReply(e.target.value)} />
          <Btn
            id="reply"
            label="Reply"
            disabled={busy || reply.trim() === ""}
            onClick={() => void run(() => handlers.onReply(c, reply, null)).then((ok) => ok && setReply(""))}
          />
        </div>
      ) : null}
      <div className="margin-actions">
        {has("resolve") ? <Btn id="resolve" label="Resolve" disabled={busy} onClick={() => void run(() => handlers.onThreadStatus(c, "resolved"))} /> : null}
        {has("reopen") ? <Btn id="reopen" label="Reopen" disabled={busy} onClick={() => void run(() => handlers.onThreadStatus(c, "open"))} /> : null}
        {has("move") ? <Btn id="move" label="Move here" disabled={busy} onClick={() => void run(() => handlers.onMove(c))} /> : null}
      </div>
      {error ? (
        <p className="margin-error" role="alert" data-testid="margin-error">
          {error}
        </p>
      ) : null}
    </>
  );
}

function Card({ c, handlers }: { c: MarginCard; handlers: MarginHandlers }) {
  const a = c.anchor;
  const where = a.paraNumber !== null ? `¶${a.paraNumber}` : "no paragraph";
  const stateAttr = c.kind === "proposal" ? (c.supersededBy && c.dto.resolution === null ? "superseded" : c.state.kind) : c.dto.status;
  return (
    <article
      className="margin-card"
      data-testid="margin-card"
      data-kind={c.kind}
      data-state={stateAttr}
      data-node-id={a.nodeId ?? ""}
      data-anchor={a.status}
      data-history={c.history ? "true" : "false"}
      onMouseEnter={() => handlers.onFocusNode(a.nodeId)}
      onMouseLeave={() => handlers.onFocusNode(null)}
      onFocus={() => handlers.onFocusNode(a.nodeId)}
      onBlur={() => handlers.onFocusNode(null)}
    >
      <header className="margin-card-head">
        <span className="margin-where" data-testid="margin-where">
          {where}
        </span>
        <span className="margin-kind">{c.kind === "proposal" ? (c.dto.trigger ? "margin agent" : "writing agent") : "comment"}</span>
      </header>
      {a.text !== null ? (
        <blockquote className="margin-anchor" data-testid="margin-anchor-text">
          {snippet(a.text)}
        </blockquote>
      ) : null}
      {a.note ? (
        <p className="margin-note" data-testid="margin-anchor-note">
          {a.note}
        </p>
      ) : null}
      {c.kind === "proposal" ? <ProposalBody c={c} handlers={handlers} /> : <ThreadBody c={c} handlers={handlers} />}
    </article>
  );
}

function Compose({ readOnly, unavailable, cursor, handlers }: Pick<MarginProps, "readOnly" | "unavailable" | "cursor" | "handlers">) {
  const { busy, error, run } = useAction();
  const [text, setText] = useState("");
  const off = readOnly || unavailable !== null || cursor === null;
  const why = readOnly ? MARGIN_COPY.replay : (unavailable ?? (cursor === null ? "Put the cursor in a paragraph to comment on it." : null));
  return (
    <form
      className="margin-compose"
      data-testid="margin-compose"
      onSubmit={(e) => {
        e.preventDefault();
      }}
    >
      <textarea
        data-testid="margin-compose-text"
        aria-label={cursor ? `Comment on ¶${cursor.paraNumber}, or ask for an edit` : "Comment or ask for an edit"}
        placeholder={cursor ? `¶${cursor.paraNumber}: a comment, or what you want changed` : "A comment, or what you want changed"}
        rows={2}
        value={text}
        disabled={off}
        onChange={(e) => setText(e.target.value)}
      />
      {why ? (
        <p className="margin-hint" data-testid="margin-compose-why">
          {why}
        </p>
      ) : null}
      <div className="margin-actions">
        <Btn id="comment" label="Comment" disabled={off || busy || text.trim() === ""} onClick={() => void run(() => handlers.onComment(text)).then((ok) => ok && setText(""))} />
        <Btn id="ask" label="Ask for an edit" disabled={off || busy || text.trim() === ""} onClick={() => void run(() => handlers.onAsk(text)).then((ok) => ok && setText(""))} />
      </div>
      {error ? (
        <p className="margin-error" role="alert" data-testid="margin-compose-error">
          {error}
        </p>
      ) : null}
    </form>
  );
}

export function Margin({ model, readOnly, showHistory, onToggleHistory, cursor, unavailable, handlers, modeBar }: MarginProps) {
  return (
    <aside className="margin" data-testid="margin" aria-label="Margin" data-readonly={readOnly ? "true" : "false"}>
      {modeBar}
      <header className="margin-head">
        <h2>Margin</h2>
        {model.total > 0 && (model.hiddenCount > 0 || showHistory) ? (
          <button type="button" data-testid="margin-history-toggle" aria-pressed={showHistory} onMouseDown={keepFocus} onClick={onToggleHistory}>
            {showHistory ? "Hide history" : `Show history (${model.hiddenCount})`}
          </button>
        ) : null}
      </header>
      {readOnly ? (
        <p className="margin-note" data-testid="margin-readonly">
          {MARGIN_COPY.replay}
        </p>
      ) : null}
      {unavailable ? (
        <p className="margin-note" data-testid="margin-unavailable">
          {unavailable}
        </p>
      ) : null}
      {model.total === 0 ? (
        <div className="margin-empty" data-testid="margin-empty">
          <p>{MARGIN_COPY.empty}</p>
          <p className="margin-hint">{MARGIN_COPY.emptyHint}</p>
        </div>
      ) : model.cards.length === 0 ? (
        <p className="margin-empty" data-testid="margin-no-open">
          {MARGIN_COPY.noOpen}
        </p>
      ) : (
        <div className="margin-cards">
          {model.cards.map((c) => (
            <Card key={c.key} c={c} handlers={handlers} />
          ))}
        </div>
      )}
      <Compose readOnly={readOnly} unavailable={unavailable} cursor={cursor} handlers={handlers} />
    </aside>
  );
}
