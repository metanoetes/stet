/**
 * Settings (Phase 3 slice A): model access and the recovery-phrase export.
 *
 * A panel, opened from a gear in the header — never a first-launch modal (guardrail G1: first launch stays silent).
 *
 * Model access. Two slots, `background` (the cheap model the Layer 3 worker runs often) and `agent` (the frontier
 * model the Main Writing Agent runs when summoned), each with provider kind / base URL / model id / key status /
 * enable toggle / "Test connection". AI is off until the author turns a slot on: both slots arrive `enabled = false`
 * and nothing here flips one on by itself. No model id is invented: Ollama's installed models are listed from
 * `/api/tags` through the port, cloud model ids are typed.
 *
 * Keys. The key input is uncontrolled; its value is read once on "Save key", handed to `storage.setModelKey`, and
 * the input is cleared. The key never enters React state, is never logged, and never comes back: the panel learns
 * only `keyPresent`, a bool. The "Test connection" button runs a real round trip on the saved config and shows
 * the transport's redacted words when it fails.
 *
 * Browser. The panel renders in `npm run dev`, but every privileged control is disabled inside a disabled
 * `<fieldset>` with the honest reason (`desktop only`). The browser has no keychain, no store and no transport.
 *
 * Recovery (G1). The phrase is the only secret that ever crosses back. It is fetched ONLY after an explicit
 * confirm, rendered into the DOM only while revealed, and removed the moment "Done" is pressed. It is never
 * logged, never put in an attribute, and never copied to the clipboard.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import type {
  CatalogEntry,
  ModelConfig,
  ModelConfigDto,
  ModelConfigId,
  ModelConfigIn,
  ProviderKind,
  SettingsUnavailableReason,
  Storage,
  TestConnectionResult,
} from "../storage";
import { StorageError } from "../storage";
import { Taste } from "./Taste";
import { unavailableReasonText } from "./unavailable";

export interface SettingsProps {
  storage: Storage;
  onClose: () => void;
}

export const MODEL_CONFIG_IDS: readonly ModelConfigId[] = ["background", "agent"];

const PROVIDER_KINDS: readonly ProviderKind[] = ["ollama", "openai-compatible", "anthropic", "gemini"];

const SLOT_TITLE: Record<ModelConfigId, string> = {
  background: "Background / Lineage model",
  agent: "Main writing agent",
};

const SLOT_HINT: Record<ModelConfigId, string> = {
  background: "Small and cheap. Runs often, in the background, to compress bursts into lineage.",
  agent: "Frontier model. Runs only when you summon it.",
};

const PROVIDER_LABEL: Record<ProviderKind, string> = {
  ollama: "Ollama (local)",
  "openai-compatible": "OpenAI-compatible",
  anthropic: "Anthropic",
  gemini: "Gemini",
};

/** The endpoint used when the base URL field is empty (mirrors `core::models::ProviderKind::default_base_url`). */
const PROVIDER_DEFAULT_BASE: Partial<Record<ProviderKind, string>> = {
  ollama: "http://127.0.0.1:11434",
  anthropic: "https://api.anthropic.com",
  gemini: "https://generativelanguage.googleapis.com",
};

const NEEDS_KEY: Record<ProviderKind, boolean> = {
  ollama: false,
  "openai-compatible": true,
  anthropic: true,
  gemini: true,
};

/** The first-launch state of a slot, which is also what the browser shows: Ollama, no model, off. */
export function emptySlot(configId: ModelConfigId): ModelConfig {
  return { configId, kind: "ollama", baseUrl: null, modelId: "", enabled: false };
}

export { unavailableReasonText };

function describeError(e: unknown): string {
  if (e instanceof StorageError) return e.message;
  return e instanceof Error ? e.message : String(e);
}

/** The base URL as the row stores it: blank means the provider default (`null`). */
function baseUrlOrNull(baseUrl: string): string | null {
  const trimmed = baseUrl.trim();
  return trimmed.length === 0 ? null : trimmed;
}

interface Notice {
  tone: "ok" | "error";
  text: string;
}

type SlotState = Record<ModelConfigId, ModelConfig>;
type KeyPresent = Record<ModelConfigId, boolean>;
type Notices = Record<ModelConfigId, Notice | null>;
type TestResults = Record<ModelConfigId, TestConnectionResult | null>;
type Catalogs = Record<ModelConfigId, CatalogEntry[] | null>;

function slotStateOf(configs: readonly ModelConfigDto[]): SlotState {
  const byId = new Map(configs.map((c) => [c.configId, c] as const));
  return {
    background: byId.get("background") ?? emptySlot("background"),
    agent: byId.get("agent") ?? emptySlot("agent"),
  };
}

function keyPresentOf(configs: readonly ModelConfigDto[]): KeyPresent {
  const byId = new Map(configs.map((c) => [c.configId, c.keyPresent] as const));
  return { background: byId.get("background") ?? false, agent: byId.get("agent") ?? false };
}

export function Settings({ storage, onClose }: SettingsProps) {
  // `undefined` while asking the port; `null` when privileged actions may run.
  const [unavailable, setUnavailable] = useState<SettingsUnavailableReason | null | undefined>(undefined);
  const [saved, setSaved] = useState<SlotState>({ background: emptySlot("background"), agent: emptySlot("agent") });
  const [draft, setDraft] = useState<SlotState>(saved);
  const [keyPresent, setKeyPresent] = useState<KeyPresent>({ background: false, agent: false });
  const [catalogs, setCatalogs] = useState<Catalogs>({ background: null, agent: null });
  const [notices, setNotices] = useState<Notices>({ background: null, agent: null });
  const [tests, setTests] = useState<TestResults>({ background: null, agent: null });
  const [busy, setBusy] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);

  // Recovery (G1): `idle` → `confirm` → `revealed`. The phrase exists in state only while `revealed`.
  const [recovery, setRecovery] = useState<"idle" | "confirm" | "revealed">("idle");
  const [phrase, setPhrase] = useState<string | null>(null);
  const [recoveryError, setRecoveryError] = useState<string | null>(null);

  // Uncontrolled on purpose: the key never becomes React state.
  const keyInputs = useRef<Record<ModelConfigId, HTMLInputElement | null>>({ background: null, agent: null });

  const disabled = unavailable !== null;

  const applyConfigs = useCallback((configs: readonly ModelConfigDto[]) => {
    const next = slotStateOf(configs);
    setSaved(next);
    setDraft(next);
    setKeyPresent(keyPresentOf(configs));
  }, []);

  useEffect(() => {
    let cancelled = false;
    setUnavailable(undefined);
    (async () => {
      try {
        const reason = await storage.settingsUnavailableReason();
        if (cancelled) return;
        setUnavailable(reason);
        if (reason === null) {
          const configs = await storage.modelConfigs();
          if (cancelled) return;
          applyConfigs(configs);
        }
      } catch (e) {
        if (cancelled) return;
        setUnavailable("vault_unavailable");
        setLoadError(describeError(e));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [storage, applyConfigs]);

  // G1: leaving the panel (close or unmount) drops any revealed phrase.
  const close = useCallback(() => {
    setPhrase(null);
    setRecovery("idle");
    onClose();
  }, [onClose]);

  useEffect(
    () => () => {
      // Unmount: nothing revealed may survive the surface that revealed it.
      setPhrase(null);
    },
    [],
  );

  const patch = (id: ModelConfigId, p: Partial<ModelConfig>) => {
    setDraft((d) => ({ ...d, [id]: { ...d[id], ...p } }));
    setNotices((n) => ({ ...n, [id]: null }));
    setTests((t) => ({ ...t, [id]: null }));
  };

  const save = async (id: ModelConfigId, next: ModelConfig, label: string) => {
    const body: ModelConfigIn = {
      config_id: id,
      kind: next.kind,
      base_url: baseUrlOrNull(next.baseUrl ?? ""),
      model_id: next.modelId.trim(),
      enabled: next.enabled,
      updated_ms: Date.now(),
    };
    setBusy(label);
    try {
      const ack = await storage.setModelConfig(body);
      const configs = await storage.modelConfigs();
      applyConfigs(configs);
      setNotices((n) => ({
        ...n,
        [id]: { tone: "ok", text: ack.kind === "durable" ? "Saved to this device." : "Saved." },
      }));
    } catch (e) {
      // The write did not happen: the form returns to what is stored, and says why.
      setDraft(saved);
      setNotices((n) => ({ ...n, [id]: { tone: "error", text: describeError(e) } }));
    } finally {
      setBusy(null);
    }
  };

  const toggleEnabled = (id: ModelConfigId, enabled: boolean) => {
    // The toggle writes through immediately, carrying the rest of the form with it.
    const next = { ...draft[id], enabled };
    setDraft((d) => ({ ...d, [id]: next }));
    void save(id, next, `enable-${id}`);
  };

  const listModels = async (id: ModelConfigId) => {
    setBusy(`catalog-${id}`);
    try {
      const entries = await storage.modelCatalog(baseUrlOrNull(draft[id].baseUrl ?? ""));
      setCatalogs((c) => ({ ...c, [id]: entries }));
      setNotices((n) => ({
        ...n,
        [id]: entries.length === 0 ? { tone: "error", text: "Ollama answered, but no model is installed." } : null,
      }));
    } catch (e) {
      setCatalogs((c) => ({ ...c, [id]: null }));
      setNotices((n) => ({ ...n, [id]: { tone: "error", text: describeError(e) } }));
    } finally {
      setBusy(null);
    }
  };

  const saveKey = async (id: ModelConfigId) => {
    const input = keyInputs.current[id];
    const key = input?.value ?? "";
    // The input is cleared first; the key then lives only in this local until the write settles.
    if (input) input.value = "";
    if (key.trim().length === 0) {
      setNotices((n) => ({ ...n, [id]: { tone: "error", text: "Type an API key first." } }));
      return;
    }
    setBusy(`key-${id}`);
    try {
      await storage.setModelKey(id, key.trim());
      const status = await storage.modelKeyStatus(id);
      setKeyPresent((k) => ({ ...k, [id]: status.present }));
      setNotices((n) => ({ ...n, [id]: { tone: "ok", text: status.present ? "Key stored in the OS keychain." : "Key stored." } }));
    } catch (e) {
      setNotices((n) => ({ ...n, [id]: { tone: "error", text: describeError(e) } }));
    } finally {
      setBusy(null);
    }
  };

  const clearKey = async (id: ModelConfigId) => {
    setBusy(`clear-key-${id}`);
    try {
      await storage.clearModelKey(id);
      const status = await storage.modelKeyStatus(id);
      setKeyPresent((k) => ({ ...k, [id]: status.present }));
      setNotices((n) => ({ ...n, [id]: status.present ? { tone: "error", text: "The key is still present." } : { tone: "ok", text: "Key removed." } }));
    } catch (e) {
      setNotices((n) => ({ ...n, [id]: { tone: "error", text: describeError(e) } }));
    } finally {
      setBusy(null);
    }
  };

  const testConnection = async (id: ModelConfigId) => {
    setBusy(`test-${id}`);
    setTests((t) => ({ ...t, [id]: null }));
    try {
      const result = await storage.testModelConnection(id);
      setTests((t) => ({ ...t, [id]: result }));
    } catch (e) {
      setTests((t) => ({ ...t, [id]: { ok: false, message: describeError(e), replyPreview: null } }));
    } finally {
      setBusy(null);
    }
  };

  const revealPhrase = async () => {
    setRecoveryError(null);
    setBusy("recovery");
    try {
      const value = await storage.exportRecoveryPhrase();
      setPhrase(value);
      setRecovery("revealed");
    } catch (e) {
      setRecovery("idle");
      setRecoveryError(describeError(e));
    } finally {
      setBusy(null);
    }
  };

  const dismissPhrase = () => {
    setPhrase(null);
    setRecovery("idle");
  };

  const isDirty = (id: ModelConfigId): boolean => {
    const a = draft[id];
    const b = saved[id];
    return a.kind !== b.kind || baseUrlOrNull(a.baseUrl ?? "") !== b.baseUrl || a.modelId.trim() !== b.modelId || a.enabled !== b.enabled;
  };

  return (
    <aside className="settings-panel" data-testid="settings-panel" aria-label="Settings" data-unavailable={unavailable ?? undefined}>
      <header className="settings-header">
        <h2>Settings</h2>
        <button type="button" data-testid="settings-close" onClick={close}>
          Close
        </button>
      </header>
      {unavailable ? (
        <p className="settings-reason" role="note" data-testid="settings-unavailable-reason" data-reason={unavailable}>
          {unavailableReasonText(unavailable)}
        </p>
      ) : null}
      {loadError ? (
        <p className="settings-reason" role="alert">
          {loadError}
        </p>
      ) : null}

      <section className="settings-section" data-testid="settings-model-access">
        <h3>Model access</h3>
        <p className="settings-lede">
          Off by default. Nothing is sent anywhere until you pick a model and turn a slot on. Keys go to the OS
          keychain and never come back to this window.
        </p>
        {MODEL_CONFIG_IDS.map((id) => {
          const d = draft[id];
          const needsKey = NEEDS_KEY[d.kind];
          const notice = notices[id];
          const result = tests[id];
          const catalog = catalogs[id];
          const dirty = isDirty(id);
          return (
            <fieldset
              key={id}
              className="model-slot"
              data-testid={`model-slot-${id}`}
              data-config-id={id}
              data-enabled={d.enabled ? "true" : "false"}
              disabled={disabled || busy !== null}
            >
              <legend>{SLOT_TITLE[id]}</legend>
              <p className="slot-hint">{SLOT_HINT[id]}</p>

              <label className="field">
                <span>Provider</span>
                <select data-testid={`kind-${id}`} value={d.kind} onChange={(e) => patch(id, { kind: e.target.value as ProviderKind })}>
                  {PROVIDER_KINDS.map((k) => (
                    <option key={k} value={k}>
                      {PROVIDER_LABEL[k]}
                    </option>
                  ))}
                </select>
              </label>

              <label className="field">
                <span>Base URL</span>
                <input
                  type="text"
                  data-testid={`base-url-${id}`}
                  value={d.baseUrl ?? ""}
                  placeholder={PROVIDER_DEFAULT_BASE[d.kind] ?? "https://… (required)"}
                  autoComplete="off"
                  spellCheck={false}
                  onChange={(e) => patch(id, { baseUrl: e.target.value })}
                />
                <small>
                  {PROVIDER_DEFAULT_BASE[d.kind]
                    ? `Empty = ${PROVIDER_DEFAULT_BASE[d.kind]}`
                    : "Required: the OpenAI-compatible endpoint has no default."}
                </small>
              </label>

              <label className="field">
                <span>Model id</span>
                <input
                  type="text"
                  data-testid={`model-id-${id}`}
                  value={d.modelId}
                  placeholder={d.kind === "ollama" ? "Pick from the installed models below, or type the name" : "Type the exact model id"}
                  autoComplete="off"
                  spellCheck={false}
                  onChange={(e) => patch(id, { modelId: e.target.value })}
                />
              </label>
              {d.kind === "ollama" ? (
                <div className="field catalog">
                  <button type="button" data-testid={`catalog-${id}`} onClick={() => void listModels(id)}>
                    List installed models
                  </button>
                  {catalog ? (
                    <select
                      data-testid={`catalog-select-${id}`}
                      value=""
                      aria-label={`Installed Ollama models for ${SLOT_TITLE[id]}`}
                      onChange={(e) => {
                        if (e.target.value) patch(id, { modelId: e.target.value });
                      }}
                    >
                      <option value="">{catalog.length === 0 ? "No model installed" : "Pick an installed model…"}</option>
                      {catalog.map((m) => (
                        <option key={m.name} value={m.name}>
                          {m.name}
                          {m.parameterSize ? ` · ${m.parameterSize}` : ""}
                        </option>
                      ))}
                    </select>
                  ) : null}
                </div>
              ) : null}

              <label className="field toggle">
                <input type="checkbox" role="switch" data-testid={`enabled-${id}`} checked={d.enabled} onChange={(e) => toggleEnabled(id, e.target.checked)} />
                <span>{d.enabled ? "On" : "Off"}</span>
              </label>

              {needsKey ? (
                <div className="field key-row">
                  <span data-testid={`key-status-${id}`} data-present={keyPresent[id] ? "true" : "false"}>
                    {keyPresent[id] ? "Key stored in the OS keychain" : "No key stored"}
                  </span>
                  <input
                    type="password"
                    data-testid={`key-input-${id}`}
                    aria-label={`API key for ${SLOT_TITLE[id]}`}
                    placeholder="API key"
                    autoComplete="off"
                    spellCheck={false}
                    ref={(el) => {
                      keyInputs.current[id] = el;
                    }}
                  />
                  <button type="button" data-testid={`key-save-${id}`} onClick={() => void saveKey(id)}>
                    Save key
                  </button>
                  {keyPresent[id] ? (
                    <button type="button" data-testid={`key-clear-${id}`} onClick={() => void clearKey(id)}>
                      Remove key
                    </button>
                  ) : null}
                </div>
              ) : (
                <p className="field key-row" data-testid={`key-status-${id}`} data-present="false">
                  No key needed for Ollama on this device.
                </p>
              )}

              <div className="field actions">
                <button type="button" data-testid={`save-${id}`} onClick={() => void save(id, draft[id], `save-${id}`)}>
                  Save
                </button>
                <button type="button" data-testid={`test-${id}`} disabled={dirty} title={dirty ? "Save the slot first" : undefined} onClick={() => void testConnection(id)}>
                  Test connection
                </button>
                {dirty ? <small>Unsaved changes</small> : null}
              </div>

              {notice ? (
                <p className={`notice is-${notice.tone}`} role={notice.tone === "error" ? "alert" : "status"} data-testid={`notice-${id}`}>
                  {notice.text}
                </p>
              ) : null}
              {result ? (
                <p className={`test-result is-${result.ok ? "ok" : "error"}`} data-testid={`test-result-${id}`} data-ok={result.ok ? "true" : "false"}>
                  {result.ok ? `Connected. The model replied: ${result.replyPreview ?? "(nothing)"}` : result.message}
                </p>
              ) : null}
            </fieldset>
          );
        })}
      </section>

      <section className="settings-section" data-testid="settings-taste">
        <h3>Writing profile</h3>
        <p className="settings-lede">
          What the app has concluded about how you write, your own rules, and what a document is allowed to
          contribute. Inspect, pin, mute or reset it here; nothing in it is ever deleted.
        </p>
        {/* Always mounted: in the browser it is read-only with every control disabled and the reason shown. */}
        <Taste storage={storage} />
      </section>

      <section className="settings-section" data-testid="settings-recovery">
        <h3>Recovery</h3>
        <p className="settings-lede">
          Your identity was generated silently on first launch. The recovery phrase is the only way to recover it
          elsewhere. It is shown only here, only after you confirm, and is never logged or copied.
        </p>
        {recovery === "idle" ? (
          <button type="button" data-testid="recovery-export" disabled={disabled || busy !== null} onClick={() => setRecovery("confirm")}>
            Export recovery phrase
          </button>
        ) : null}
        {recovery === "confirm" ? (
          <div className="recovery-confirm" role="alertdialog" aria-label="Confirm recovery phrase export" data-testid="recovery-confirm">
            <p>Anyone who sees these words can sign as you. Reveal them only somewhere private, and never paste them into another app.</p>
            <div className="field actions">
              <button type="button" data-testid="recovery-cancel" onClick={() => setRecovery("idle")}>
                Cancel
              </button>
              <button type="button" data-testid="recovery-reveal" disabled={busy !== null} onClick={() => void revealPhrase()}>
                Reveal
              </button>
            </div>
          </div>
        ) : null}
        {recovery === "revealed" && phrase !== null ? (
          <div className="recovery-reveal" data-testid="recovery-reveal">
            <output data-testid="recovery-phrase">{phrase}</output>
            <div className="field actions">
              <button type="button" data-testid="recovery-done" onClick={dismissPhrase}>
                Done
              </button>
            </div>
          </div>
        ) : null}
        {recoveryError ? (
          <p className="notice is-error" role="alert" data-testid="recovery-error">
            {recoveryError}
          </p>
        ) : null}
      </section>
    </aside>
  );
}
