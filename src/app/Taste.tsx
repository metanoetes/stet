/**
 * The Author Taste Profile panel (Phase 3 slice B2; spec `docs/taste-profile.md`). Reachable from Settings.
 *
 * Functional first. It lists what the app has concluded about how you write, lets you pin / mute / unmute a trait,
 * keeps your hand-written Author Rules, shows and sets this document's scope, and offers a reset.
 *
 * What it will NOT do, on purpose:
 *   - delete anything. A reset moves a watermark, a mute is a state, a retired rule keeps its row; the confirm says so.
 *   - render an evidence id. A trait shows how many records it rests on (`evidenceCount`) and nothing more: the
 *     pointers are for Ghost View (slice C), and until that exists a link would go nowhere.
 *   - guess. Every write goes through the port and the panel re-reads afterwards, so what is shown is what is stored;
 *     a call that wrote nothing says "Nothing to change." rather than claiming a save.
 *
 * Browser dev build: the store does not exist there, so the panel renders read-only with the honest reason, controls
 * disabled (the same `desktop_only` reason Settings shows), and an empty profile.
 */
import { useCallback, useEffect, useState } from "react";
import type { DocTasteScope } from "../core/taste/compose";
import type {
  SettingsUnavailableReason,
  Storage,
  TasteProfileDto,
  TasteTraitDto,
  TasteWriteResult,
  TraitStatus,
} from "../storage";
import { StorageError } from "../storage";
import { unavailableReasonText } from "./unavailable";

export interface TasteProps {
  storage: Storage;
  /** The document whose profile to show. Omitted: the vault's default document. */
  docId?: string | null;
  onClose?: () => void;
}

export const DOC_SCOPES: readonly DocTasteScope[] = ["global", "document_only", "excluded"];

const DOC_SCOPE_LABEL: Record<DocTasteScope, string> = {
  global: "Global: shares your voice with your other documents",
  document_only: "This document only: its own traits and rules, nothing from elsewhere",
  excluded: "Excluded: contributes nothing and receives no profile; no extraction is run on it",
};

const STATUS_TEXT: Record<TraitStatus, string> = {
  in_context: "in the writing agent's context",
  omitted: "left out by the 40-trait cap (oldest unpinned first)",
  set_aside: "set aside by a reset (kept, with its evidence)",
  muted: "muted: never sent to the writing agent; sent to the lineage extractor as “do not conclude”",
};

/** The words for a scope, in the list. */
function scopeText(t: { scope: "global" | "document" }): string {
  return t.scope === "global" ? "global" : "this document";
}

function describeError(e: unknown): string {
  if (e instanceof StorageError) return e.message;
  return e instanceof Error ? e.message : String(e);
}

interface Notice {
  tone: "ok" | "error";
  text: string;
}

type ResetKind = "global" | "document";

/** In-context traits first, in the order the agent will read them; then the rest by id. */
function displayOrder(p: TasteProfileDto): TasteTraitDto[] {
  const rank = new Map(p.effective.traits.map((t, i) => [t.traitId, i] as const));
  return [...p.traits].sort((a, b) => {
    const ra = rank.get(a.traitId);
    const rb = rank.get(b.traitId);
    if (ra !== undefined && rb !== undefined) return ra - rb;
    if (ra !== undefined) return -1;
    if (rb !== undefined) return 1;
    return a.traitId - b.traitId;
  });
}

export function Taste({ storage, docId: docIdProp, onClose }: TasteProps) {
  const [loaded, setLoaded] = useState(false);
  const [unavailable, setUnavailable] = useState<SettingsUnavailableReason | null>(null);
  const [docId, setDocId] = useState<string | null>(null);
  const [profile, setProfile] = useState<TasteProfileDto | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [notice, setNotice] = useState<Notice | null>(null);
  const [resetting, setResetting] = useState<ResetKind | null>(null);
  const [ruleText, setRuleText] = useState("");
  const [rulePriority, setRulePriority] = useState("0");
  const [ruleScope, setRuleScope] = useState<"global" | "document">("global");

  useEffect(() => {
    let cancelled = false;
    setLoaded(false);
    (async () => {
      try {
        const reason = await storage.settingsUnavailableReason();
        if (cancelled) return;
        setUnavailable(reason);
        if (reason !== null) {
          setDocId(null);
          setProfile(null);
          return;
        }
        const id = docIdProp ?? (await storage.identity())?.defaultDocId ?? null;
        if (cancelled) return;
        setDocId(id);
        setProfile(id === null ? null : await storage.tasteProfile(id));
      } catch (e) {
        if (cancelled) return;
        setNotice({ tone: "error", text: describeError(e) });
      } finally {
        if (!cancelled) setLoaded(true);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [storage, docIdProp]);

  const reload = useCallback(async (id: string) => {
    setProfile(await storage.tasteProfile(id));
  }, [storage]);

  /** One write, then a re-read: the panel shows what is stored, and says plainly when nothing was written. */
  const act = async (label: string, write: () => Promise<TasteWriteResult>, done: string) => {
    if (docId === null) return;
    setBusy(label);
    try {
      const result = await write();
      await reload(docId);
      setNotice({ tone: "ok", text: result.changed ? done : "Nothing to change." });
    } catch (e) {
      setNotice({ tone: "error", text: describeError(e) });
      try {
        await reload(docId); // whatever happened, show what is actually stored
      } catch {
        /* the error above is the one worth showing */
      }
    } finally {
      setBusy(null);
    }
  };

  const readOnly = unavailable !== null || docId === null || profile === null;
  const controlsOff = readOnly || busy !== null;
  const reason: string | null =
    unavailable !== null
      ? unavailableReasonText(unavailable)
      : loaded && docId === null
        ? "No document is open, so there is no profile to show."
        : null;

  const traits = profile ? displayOrder(profile) : [];
  const liveRules = profile ? profile.rules.filter((r) => r.live) : [];
  const retiredRules = profile ? profile.rules.filter((r) => !r.live) : [];
  const docScope: DocTasteScope = profile?.settings.docScope ?? "global";
  const vaultOnly = profile?.settings.vaultOnly ?? false;

  const submitRule = async () => {
    const priority = Number(rulePriority);
    if (docId === null) return;
    if (ruleText.trim().length === 0) {
      setNotice({ tone: "error", text: "Write the rule first." });
      return;
    }
    if (!Number.isInteger(priority)) {
      setNotice({ tone: "error", text: "Priority is a whole number; higher comes first." });
      return;
    }
    await act("add-rule", () => storage.tasteAddRule(docId, ruleScope, ruleText, priority), "Rule added.");
    setRuleText("");
  };

  return (
    <section className="taste-panel" data-testid="taste-panel" aria-label="Author taste profile" data-read-only={readOnly ? "true" : "false"}>
      <header className="settings-header">
        <h3>Author taste profile</h3>
        {onClose ? (
          <button type="button" data-testid="taste-close" onClick={onClose}>
            Close
          </button>
        ) : null}
      </header>
      <p className="settings-lede">
        How the app thinks you write, and what it may tell a model about it. Everything here is inspectable and
        reversible in the way that matters: nothing is ever deleted, and every claim keeps the evidence behind it.
      </p>
      {reason ? (
        <p className="settings-reason" role="note" data-testid="taste-unavailable-reason">
          {reason}
        </p>
      ) : null}
      {notice ? (
        <p className={`notice is-${notice.tone}`} role={notice.tone === "error" ? "alert" : "status"} data-testid="taste-notice">
          {notice.text}
        </p>
      ) : null}

      <fieldset disabled={controlsOff} className="taste-body" data-testid="taste-body">
        <section className="settings-section" data-testid="taste-scope-section">
          <h4>This document</h4>
          <label className="field">
            <span>Scope</span>
            <select
              data-testid="taste-scope"
              value={docScope}
              onChange={(e) => {
                const next = e.target.value as DocTasteScope;
                if (docId !== null) void act("scope", () => storage.docSetTasteScope(docId, next), "Scope saved.");
              }}
            >
              {DOC_SCOPES.map((s) => (
                <option key={s} value={s}>
                  {DOC_SCOPE_LABEL[s]}
                </option>
              ))}
            </select>
          </label>
          {docScope === "excluded" ? (
            <p className="slot-hint" data-testid="taste-excluded-note">
              This document is excluded: nothing from it reaches the profile and none of it is sent to a model for
              lineage extraction. Change the scope back at any time.
            </p>
          ) : null}
          <label className="field">
            <span>
              <input
                type="checkbox"
                data-testid="vault-only-toggle"
                checked={vaultOnly}
                disabled={controlsOff}
                onChange={(e) => {
                  const next = e.target.checked;
                  if (docId !== null) {
                    void act(
                      "vault-only",
                      () => storage.docSetVaultOnly(docId, next),
                      next ? "This document is vault-only." : "Vault-only turned off for this document.",
                    );
                  }
                }}
              />{" "}
              Vault-only
            </span>
          </label>
          {vaultOnly ? (
            <p className="slot-hint" data-testid="vault-only-note">
              Vault-only: nothing from this document is sent to a model or an agent — no edit requests, no lineage
              extraction, and no Hermes turns. Refused in the store, not hidden in the interface. Change it back at any
              time.
            </p>
          ) : null}
        </section>

        <section className="settings-section" data-testid="taste-traits-section">
          <h4>What the app has concluded</h4>
          {profile ? (
            <p className="slot-hint" data-testid="taste-counts">
              In context: {profile.effective.traits.length} trait{profile.effective.traits.length === 1 ? "" : "s"},{" "}
              {profile.effective.rules.length} rule{profile.effective.rules.length === 1 ? "" : "s"}
              {profile.effective.omitted > 0 ? (
                <>
                  {" "}
                  — <strong data-testid="taste-omitted">omitted {profile.effective.omitted}</strong> by the cap
                </>
              ) : null}
            </p>
          ) : null}
          {traits.length === 0 ? (
            <p className="slot-hint" data-testid="taste-no-traits">
              Nothing has been concluded about your writing yet. Traits appear here once a background model is
              enabled in Settings and has read your edit history. Your own rules below work without one.
            </p>
          ) : (
            <ul className="taste-traits" data-testid="taste-traits">
              {traits.map((t) => (
                <li key={t.traitId} data-testid={`trait-${t.traitId}`} data-state={t.state} data-status={t.status}>
                  <p className="trait-statement">{t.statement}</p>
                  <p className="slot-hint">
                    <span data-testid={`trait-state-${t.traitId}`}>{t.state}</span> · {scopeText(t)} ·{" "}
                    <span data-testid={`trait-evidence-${t.traitId}`}>
                      Evidence: {t.evidenceCount} record{t.evidenceCount === 1 ? "" : "s"}
                    </span>{" "}
                    · {STATUS_TEXT[t.status]}
                  </p>
                  <div className="field actions">
                    {t.state === "pinned" ? (
                      <button type="button" data-testid={`unpin-${t.traitId}`} onClick={() => void act(`unpin-${t.traitId}`, () => storage.tasteSetTraitState(docId ?? "", t.traitId, "active"), "Unpinned.")}>
                        Unpin
                      </button>
                    ) : (
                      <button type="button" data-testid={`pin-${t.traitId}`} onClick={() => void act(`pin-${t.traitId}`, () => storage.tasteSetTraitState(docId ?? "", t.traitId, "pinned"), "Pinned.")}>
                        Pin
                      </button>
                    )}
                    {t.state === "muted" ? (
                      <button type="button" data-testid={`unmute-${t.traitId}`} onClick={() => void act(`unmute-${t.traitId}`, () => storage.tasteSetTraitState(docId ?? "", t.traitId, "active"), "Unmuted.")}>
                        Unmute
                      </button>
                    ) : (
                      <button type="button" data-testid={`mute-${t.traitId}`} onClick={() => void act(`mute-${t.traitId}`, () => storage.tasteSetTraitState(docId ?? "", t.traitId, "muted"), "Muted.")}>
                        Mute
                      </button>
                    )}
                  </div>
                </li>
              ))}
            </ul>
          )}
        </section>

        <section className="settings-section" data-testid="taste-rules-section">
          <h4>Author rules</h4>
          <p className="slot-hint">Written by you, never inferred, never retired for you. Higher priority first.</p>
          {liveRules.length === 0 ? (
            <p className="slot-hint" data-testid="taste-no-rules">
              No rules yet. Try “never use the word ‘suddenly’” or “third person only”.
            </p>
          ) : (
            <ul className="taste-rules" data-testid="taste-rules">
              {liveRules.map((r) => (
                <li key={r.ruleId} data-testid={`rule-${r.ruleId}`}>
                  <span className="rule-text">{r.text}</span>{" "}
                  <span className="slot-hint">
                    (priority {r.priority}, {scopeText(r)})
                  </span>{" "}
                  <button type="button" data-testid={`retire-${r.ruleId}`} onClick={() => void act(`retire-${r.ruleId}`, () => storage.tasteRetireRule(r.ruleId), "Rule retired.")}>
                    Retire
                  </button>
                </li>
              ))}
            </ul>
          )}
          {retiredRules.length > 0 ? (
            <details data-testid="taste-retired-rules">
              <summary>
                {retiredRules.length} retired rule{retiredRules.length === 1 ? "" : "s"} (kept, not in use)
              </summary>
              <ul>
                {retiredRules.map((r) => (
                  <li key={r.ruleId} data-testid={`retired-rule-${r.ruleId}`}>
                    {r.text}
                  </li>
                ))}
              </ul>
            </details>
          ) : null}
          <div className="rule-form" data-testid="taste-rule-form">
            <label className="field">
              <span>New rule</span>
              <input
                type="text"
                data-testid="rule-text"
                value={ruleText}
                maxLength={280}
                onChange={(e) => setRuleText(e.target.value)}
                placeholder="e.g. no em-dashes"
              />
            </label>
            <label className="field">
              <span>Priority</span>
              <input type="number" data-testid="rule-priority" step={1} value={rulePriority} onChange={(e) => setRulePriority(e.target.value)} />
            </label>
            <label className="field">
              <span>Applies to</span>
              <select data-testid="rule-scope" value={ruleScope} onChange={(e) => setRuleScope(e.target.value as "global" | "document")}>
                <option value="global">all documents</option>
                <option value="document">this document only</option>
              </select>
            </label>
            <button type="button" data-testid="rule-add" onClick={() => void submitRule()}>
              Add rule
            </button>
          </div>
        </section>

        <section className="settings-section" data-testid="taste-reset-section">
          <h4>Reset profile</h4>
          {resetting === null ? (
            <div className="field actions">
              <button type="button" data-testid="reset-global" onClick={() => setResetting("global")}>
                Reset profile everywhere…
              </button>
              <button type="button" data-testid="reset-document" onClick={() => setResetting("document")}>
                Reset this document’s traits…
              </button>
            </div>
          ) : (
            <div className="reset-confirm" role="alertdialog" aria-label="Confirm profile reset" data-testid="reset-confirm" data-kind={resetting}>
              <p>
                {resetting === "global"
                  ? "Set aside everything inferred about your writing so far, in every document?"
                  : "Set aside everything inferred from this document so far?"}
              </p>
              <p data-testid="reset-explainer">
                Reset only moves a date: traits observed before it stop being used, and new ones accumulate from now.
                It does not delete anything. Your edit history and Ghost View evidence are untouched, set-aside
                traits stay on this list with their evidence, traits you muted stay muted, and your Author Rules
                stay. Pinned traits from before the reset are set aside too.
              </p>
              <div className="field actions">
                <button type="button" data-testid="reset-cancel" onClick={() => setResetting(null)}>
                  Cancel
                </button>
                <button
                  type="button"
                  data-testid="reset-go"
                  onClick={() => {
                    const kind = resetting;
                    setResetting(null);
                    if (docId === null) return;
                    void act(
                      "reset",
                      () => (kind === "global" ? storage.tasteReset("global") : storage.tasteReset("document", docId)),
                      kind === "global" ? "Profile reset everywhere. Nothing was deleted." : "This document’s traits were reset. Nothing was deleted.",
                    );
                  }}
                >
                  Reset
                </button>
              </div>
            </div>
          )}
        </section>
      </fieldset>
    </section>
  );
}
