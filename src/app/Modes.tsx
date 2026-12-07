/**
 * The mode bar (Phase 4 slice B): what the margin agent may do, chosen per document, shown beside the margin.
 *
 * Drawing only. Which recipes a mode runs is Rust's table lookup (`core::recipes::allowed_recipes`), and this file cannot
 * name a recipe to run: it can choose a mode, unmute a recipe, start a Whole-Work Upgrade with an Active profile's list, and
 * cancel it. The words are honest by construction: every mode shows what it may do, and the promises that hold in every
 * Active mode are stated where the author chooses one.
 *
 * Rules the drawing must not break:
 *   - switching modes is always allowed, replaying or not; while replaying, nothing is produced and the bar says so;
 *   - Whole-Work Upgrade is a Summoned-mode, manual action: it is disabled elsewhere, with the reason said;
 *   - nothing here takes focus, so a click leaves the author's cursor where it was.
 */
import { useState } from "react";
import { ACTIVE_PROMISES, MODES, MODE_ORDER, RECIPE_LABEL } from "../core/agent/modes";
import type { AgentMode, AgentSessionView } from "../core/agent/modes";

export type ModeOutcome = Promise<string | null>;

export interface ModeBarProps {
  session: AgentSessionView;
  /** Why the agent cannot be used at all (the browser has no agent), or null. */
  unavailable: string | null;
  /** The editor is replaying history. */
  replaying: boolean;
  /** One sentence about the last pass, or null. */
  note: string | null;
  sweep: { running: boolean; note: string | null };
  onSetMode(mode: AgentMode): ModeOutcome;
  onUnmute(recipe: AgentSessionView["mutedRecipes"][number]): ModeOutcome;
  onWholeWork(profile: Exclude<AgentMode, "summoned">): ModeOutcome;
  onCancelSweep(): void;
}

export const MODE_COPY = {
  replay: "Replaying history: the margin agent is paused until you return to the present.",
  sweepNeedsSummoned: "Whole-Work Upgrade is a Summoned-mode action: switch to Summoned to run it.",
  sweepIntro: "Walks every paragraph once and may leave up to five notes. Runs only when you press it; you can cancel, and notes already made stay.",
} as const;

const keepFocus = (e: { preventDefault(): void }) => e.preventDefault();

export function ModeBar({ session, unavailable, replaying, note, sweep, onSetMode, onUnmute, onWholeWork, onCancelSweep }: ModeBarProps) {
  const [error, setError] = useState<string | null>(null);
  const [profile, setProfile] = useState<Exclude<AgentMode, "summoned">>("active_revising");
  const off = unavailable !== null;
  const attempt = async (f: () => ModeOutcome) => {
    setError(null);
    try {
      setError(await f());
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  const sweepOff = off || replaying || session.mode !== "summoned" || sweep.running;
  const sweepWhy = off ? unavailable : replaying ? MODE_COPY.replay : session.mode !== "summoned" ? MODE_COPY.sweepNeedsSummoned : null;

  return (
    <section className="modebar" data-testid="modebar" data-mode={session.mode} aria-label="Margin agent mode">
      <h3 className="modebar-title">Margin agent</h3>
      <div role="radiogroup" aria-label="Margin agent mode" className="modebar-modes">
        {MODE_ORDER.map((id) => {
          const m = MODES[id];
          const selected = session.mode === id;
          return (
            <button
              key={id}
              type="button"
              role="radio"
              aria-checked={selected}
              className={`modebar-mode${selected ? " is-selected" : ""}`}
              data-testid={`mode-${id}`}
              disabled={off}
              onMouseDown={keepFocus}
              onClick={() => void attempt(() => onSetMode(id))}
            >
              <span className="modebar-label">{m.label}</span>
              <span className="modebar-desc" data-testid={`mode-desc-${id}`}>
                {m.description}
              </span>
            </button>
          );
        })}
      </div>
      {session.mode !== "summoned" ? (
        <p className="margin-hint" data-testid="mode-promises">
          {ACTIVE_PROMISES}
        </p>
      ) : null}
      {off ? (
        <p className="margin-note" data-testid="mode-unavailable">
          {unavailable}
        </p>
      ) : null}
      {replaying && session.mode !== "summoned" ? (
        <p className="margin-note" data-testid="mode-replay">
          {MODE_COPY.replay}
        </p>
      ) : null}
      {note ? (
        <p className="margin-hint" data-testid="mode-note" role="status">
          {note}
        </p>
      ) : null}
      {session.mutedRecipes.length > 0 ? (
        <ul className="modebar-muted" data-testid="mode-muted">
          {session.mutedRecipes.map((r) => (
            <li key={r}>
              <span>{RECIPE_LABEL[r]} muted</span>
              <button type="button" data-testid={`mode-unmute-${r}`} onMouseDown={keepFocus} onClick={() => void attempt(() => onUnmute(r))}>
                Unmute
              </button>
            </li>
          ))}
        </ul>
      ) : null}
      <div className="modebar-sweep" data-testid="modebar-sweep">
        <div className="margin-actions">
          <select
            aria-label="Recipes the sweep uses"
            data-testid="sweep-profile"
            value={profile}
            disabled={sweepOff}
            onChange={(e) => setProfile(e.target.value as Exclude<AgentMode, "summoned">)}
          >
            <option value="active_revising">Revising recipes (all five)</option>
            <option value="active_drafting">Drafting recipes (the quiet two)</option>
          </select>
          {sweep.running ? (
            <button type="button" data-testid="sweep-cancel" onMouseDown={keepFocus} onClick={onCancelSweep}>
              Cancel sweep
            </button>
          ) : (
            <button type="button" data-testid="sweep-start" disabled={sweepOff} onMouseDown={keepFocus} onClick={() => void attempt(() => onWholeWork(profile))}>
              Whole-Work Upgrade
            </button>
          )}
        </div>
        <p className="margin-hint" data-testid="sweep-hint">
          {sweep.running ? "Sweeping the document…" : (sweepWhy ?? MODE_COPY.sweepIntro)}
        </p>
        {sweep.note ? (
          <p className="margin-hint" data-testid="sweep-note" role="status">
            {sweep.note}
          </p>
        ) : null}
      </div>
      {error ? (
        <p className="margin-error" role="alert" data-testid="mode-error">
          {error}
        </p>
      ) : null}
    </section>
  );
}
