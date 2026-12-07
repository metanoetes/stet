// @vitest-environment jsdom
// Settings panel (Phase 3 slice A): disabled-on-browser with an honest reason, key status never rendered as key
// material, the enable toggle writes through the port, and guardrail G1 for the recovery phrase.
import { createElement } from "react";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { beforeAll, describe, expect, it } from "vitest";
import { createMemoryStorage, marginMethodsOf } from "../storage/memory";
import { DESKTOP_ONLY } from "../storage/memory";
import type { CatalogEntry, ModelConfigDto, ModelConfigId, ModelConfigIn, Storage, TestConnectionResult } from "../storage/port";
import { StorageError } from "../storage/port";
import { Settings, emptySlot, unavailableReasonText } from "./Settings";

const PHRASE = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima november";
const KEY = "sk-tes...-FAKE-0123456789";

beforeAll(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
});

interface FakeOptions {
  configs?: ModelConfigDto[];
  unavailable?: "desktop_only" | "vault_unavailable" | null;
  phrase?: string;
  test?: TestConnectionResult;
  catalog?: CatalogEntry[];
  rejectConfigWith?: (cfg: ModelConfigIn) => StorageError | null;
}

interface Fake extends Storage {
  calls: Record<string, unknown[][]>;
}

function dto(id: ModelConfigId, over: Partial<ModelConfigDto> = {}): ModelConfigDto {
  return { ...emptySlot(id), updatedMs: 1, keyPresent: false, ...over };
}

/** A desktop-shaped storage fake: every Settings call is recorded, and the two slots round-trip through `setModelConfig`. */
function desktopFake(o: FakeOptions = {}): Fake {
  const base = createMemoryStorage();
  const calls: Record<string, unknown[][]> = {};
  const rec = (name: string, args: unknown[]) => {
    (calls[name] ??= []).push(args);
  };
  let configs: ModelConfigDto[] = o.configs ?? [dto("background"), dto("agent")];
  const fake: Fake = {
    calls,
    appendChanges: (c, m) => base.appendChanges(c, m),
    appendEvents: (b) => base.appendEvents(b),
    loadDoc: (d) => base.loadDoc(d),
    l2Bursts: (d, a, b) => base.l2Bursts(d, a, b),
    ready: () => base.ready(),
    openFailure: () => base.openFailure(),
    identity: () => base.identity(),
    settingsUnavailableReason: async () => {
      rec("settingsUnavailableReason", []);
      return o.unavailable ?? null;
    },
    modelConfigs: async () => {
      rec("modelConfigs", []);
      return configs.map((c) => ({ ...c }));
    },
    setModelConfig: async (cfg) => {
      rec("setModelConfig", [cfg]);
      const rejection = o.rejectConfigWith?.(cfg);
      if (rejection) throw rejection;
      const id = cfg.config_id;
      const previous = configs.find((c) => c.configId === id);
      configs = [
        ...configs.filter((c) => c.configId !== id),
        { configId: id, kind: cfg.kind, baseUrl: cfg.base_url, modelId: cfg.model_id, enabled: cfg.enabled, updatedMs: cfg.updated_ms, keyPresent: previous?.keyPresent ?? false },
      ];
      return { kind: "memory" };
    },
    setModelKey: async (id, key) => {
      rec("setModelKey", [id, key]);
      configs = configs.map((c) => (c.configId === id ? { ...c, keyPresent: true } : c));
    },
    modelKeyStatus: async (id) => {
      rec("modelKeyStatus", [id]);
      return { present: configs.find((c) => c.configId === id)?.keyPresent ?? false };
    },
    clearModelKey: async (id) => {
      rec("clearModelKey", [id]);
      configs = configs.map((c) => (c.configId === id ? { ...c, keyPresent: false } : c));
    },
    modelCatalog: async (baseUrl) => {
      rec("modelCatalog", [baseUrl]);
      return o.catalog ?? [];
    },
    testModelConnection: async (id) => {
      rec("testModelConnection", [id]);
      return o.test ?? { ok: false, message: "not scripted", replyPreview: null };
    },
    exportRecoveryPhrase: async () => {
      rec("exportRecoveryPhrase", []);
      return o.phrase ?? PHRASE;
    },
    // The taste profile has its own panel and its own tests (taste.test.ts); Settings only links to it.
    tasteProfile: (d) => base.tasteProfile(d),
    tasteSetTraitState: (d, t, s) => base.tasteSetTraitState(d, t, s),
    tasteAddRule: (d, sc, t, p) => base.tasteAddRule(d, sc, t, p),
    tasteRetireRule: (r) => base.tasteRetireRule(r),
    tasteReset: (sc, d) => base.tasteReset(sc, d),
    docSetTasteScope: (d, sc) => base.docSetTasteScope(d, sc),
    docSetVaultOnly: (d, v) => base.docSetVaultOnly(d, v),
    // Ghost View's reads (slice C): Settings does not use them.
    lineageForNode: (d, n) => base.lineageForNode(d, n),
    lineageIndex: (d) => base.lineageIndex(d),
    lineageParagraphMap: (d) => base.lineageParagraphMap(d),
    ...marginMethodsOf(base),
  };
  // Slot order like the Rust command: background first.
  configs = ["background", "agent"].map((id) => configs.find((c) => c.configId === id) ?? dto(id as ModelConfigId));
  return fake;
}

async function mount(storage: Storage): Promise<{ host: HTMLElement; root: ReturnType<typeof createRoot>; closes: () => number }> {
  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  let closed = 0;
  await act(async () => {
    root.render(createElement(Settings, { storage, onClose: () => (closed += 1) }));
  });
  // Let the port's initial `settingsUnavailableReason` + `modelConfigs` settle.
  await act(async () => {
    for (let i = 0; i < 20; i++) {
      const settled = host.querySelector("[data-testid=settings-unavailable-reason]") !== null || host.querySelector("fieldset")?.matches(":disabled") === false;
      if (settled) break;
      await new Promise((r) => setTimeout(r, 5));
    }
  });
  return { host, root, closes: () => closed };
}

async function unmount(root: ReturnType<typeof createRoot>) {
  await act(async () => root.unmount());
}

function q<T extends Element>(host: HTMLElement, sel: string): T {
  const el = host.querySelector<T>(sel);
  if (!el) throw new Error(`missing ${sel}`);
  return el;
}

async function click(host: HTMLElement, sel: string) {
  await act(async () => {
    q<HTMLElement>(host, sel).click();
  });
}

async function typeInto(host: HTMLElement, sel: string, value: string) {
  await act(async () => {
    const el = q<HTMLInputElement>(host, sel);
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    setter.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

async function select(host: HTMLElement, sel: string, value: string) {
  await act(async () => {
    const el = q<HTMLSelectElement>(host, sel);
    const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")!.set!;
    setter.call(el, value);
    el.dispatchEvent(new Event("change", { bubbles: true }));
  });
}

describe("Settings in the browser build", () => {
  it("renders the panel but disables every privileged action with the honest desktop-only reason", async () => {
    const mem = createMemoryStorage();
    const { host, root } = await mount(mem);
    expect(q(host, "[data-testid=settings-panel]")).toBeTruthy();
    const reason = q<HTMLElement>(host, "[data-testid=settings-unavailable-reason]");
    expect(reason.dataset.reason).toBe("desktop_only");
    expect(reason.textContent).toContain("Desktop only");
    // Both slots are visible, each inside a disabled fieldset.
    for (const id of ["background", "agent"] as const) {
      const slot = q<HTMLFieldSetElement>(host, `[data-testid=model-slot-${id}]`);
      expect(slot.disabled).toBe(true);
      expect(slot.textContent).toContain("Off");
    }
    // Every button in the panel (except Close) is disabled: nothing privileged can be clicked.
    const enabledButtons = Array.from(host.querySelectorAll<HTMLButtonElement>("button"))
      .filter((b) => !b.matches(":disabled"))
      .map((b) => b.dataset.testid);
    expect(enabledButtons).toEqual(["settings-close"]);
    for (const b of host.querySelectorAll<HTMLButtonElement>("button")) {
      if (b.dataset.testid !== "settings-close") expect(b.matches(":disabled"), b.dataset.testid).toBe(true);
    }
    // Every input and select inside the slots is disabled too.
    for (const el of host.querySelectorAll<HTMLInputElement | HTMLSelectElement>("fieldset input, fieldset select")) {
      expect(el.matches(":disabled"), `${el.tagName} ${el.dataset.testid ?? ""}`).toBe(true);
    }
    // Nothing was asked of a keychain or a phrase: the browser adapter refuses each one with the same honest error.
    await expect(mem.exportRecoveryPhrase()).rejects.toBe(DESKTOP_ONLY);
    await expect(mem.setModelKey("agent", KEY)).rejects.toBe(DESKTOP_ONLY);
    await expect(mem.testModelConnection("agent")).rejects.toBe(DESKTOP_ONLY);
    expect(host.textContent).not.toContain(PHRASE);
    expect(host.textContent).not.toContain(KEY);
    await unmount(root);
  });

  it("names the vault-unavailable reason the same way", async () => {
    const { host, root } = await mount(desktopFake({ unavailable: "vault_unavailable" }));
    const reason = q<HTMLElement>(host, "[data-testid=settings-unavailable-reason]");
    expect(reason.dataset.reason).toBe("vault_unavailable");
    expect(reason.textContent).toContain("vault did not open");
    expect(q<HTMLFieldSetElement>(host, "[data-testid=model-slot-background]").disabled).toBe(true);
    expect(unavailableReasonText("desktop_only")).toMatch(/Desktop only/);
    expect(unavailableReasonText("vault_unavailable")).toMatch(/did not open/);
    await unmount(root);
  });
});

describe("Settings model access (desktop)", () => {
  it("shows key status as a fact, never the key, and clears the key input after saving", async () => {
    const fake = desktopFake({ configs: [dto("background", { kind: "anthropic", modelId: "claude-3-5-haiku-latest", keyPresent: true }), dto("agent")] });
    const { host, root } = await mount(fake);
    const status = q<HTMLElement>(host, "[data-testid=key-status-background]");
    expect(status.dataset.present).toBe("true");
    expect(status.textContent).toContain("Key stored in the OS keychain");
    expect(q(host, "[data-testid=key-status-agent]").textContent).toContain("No key needed for Ollama");

    // Saving a key: the port receives the typed value exactly once, the input is cleared, and nothing shows it.
    const input = q<HTMLInputElement>(host, "[data-testid=key-input-background]");
    await typeInto(host, "[data-testid=key-input-background]", KEY);
    expect(input.value).toBe(KEY);
    expect(host.textContent).not.toContain(KEY);
    await click(host, "[data-testid=key-save-background]");
    expect(fake.calls.setModelKey).toEqual([["background", KEY]]);
    expect(input.value).toBe("");
    expect(host.innerHTML).not.toContain(KEY);
    expect(host.textContent).not.toContain(KEY);
    expect(fake.calls.exportRecoveryPhrase).toBeUndefined();

    // Removing the key goes through the port and flips the status.
    await click(host, "[data-testid=key-clear-background]");
    expect(fake.calls.clearModelKey).toEqual([["background"]]);
    expect(q<HTMLElement>(host, "[data-testid=key-status-background]").dataset.present).toBe("false");

    // An empty key never reaches the port.
    await click(host, "[data-testid=key-save-background]");
    expect(fake.calls.setModelKey).toHaveLength(1);
    expect(q(host, "[data-testid=notice-background]").textContent).toContain("Type an API key first");
    await unmount(root);
  });

  it("writes the enable toggle through the port with the rest of the form, and reverts when the vault refuses", async () => {
    const fake = desktopFake({
      configs: [dto("background", { modelId: "llama3.2:latest" }), dto("agent", { kind: "openai-compatible", baseUrl: "https://api.openai.com", modelId: "" })],
      rejectConfigWith: (cfg) => (cfg.enabled && cfg.model_id.length === 0 ? new StorageError("invalid", "invalid config: an enabled config needs a model id") : null),
    });
    const { host, root } = await mount(fake);
    const bg = q<HTMLInputElement>(host, "[data-testid=enabled-background]");
    expect(bg.checked).toBe(false);
    await click(host, "[data-testid=enabled-background]");
    expect(bg.checked).toBe(true);
    expect(fake.calls.setModelConfig).toEqual([
      [{ config_id: "background", kind: "ollama", base_url: null, model_id: "llama3.2:latest", enabled: true, updated_ms: expect.any(Number) }],
    ]);
    expect(q(host, "[data-testid=notice-background]").textContent).toContain("Saved");
    // Re-fetched from the port after the write: the toggle reflects the stored row, not a wish.
    expect(fake.calls.modelConfigs?.length).toBeGreaterThanOrEqual(2);
    expect(q<HTMLInputElement>(host, "[data-testid=enabled-background]").checked).toBe(true);

    // A model id typed by hand (never invented) is trimmed and saved with the slot.
    await typeInto(host, "[data-testid=model-id-agent]", "  gpt-4o-mini  ");
    await click(host, "[data-testid=save-agent]");
    const saved = fake.calls.setModelConfig!.at(-1)![0] as ModelConfigIn;
    expect(saved).toMatchObject({ config_id: "agent", kind: "openai-compatible", base_url: "https://api.openai.com", model_id: "gpt-4o-mini", enabled: false });
    expect(q(host, "[data-testid=notice-agent]").textContent).toContain("Saved");

    // Enabling a slot with no model is refused by the vault: the toggle returns to Off and says why.
    const empty = desktopFake({
      configs: [dto("background"), dto("agent")],
      rejectConfigWith: (cfg) => (cfg.enabled ? new StorageError("invalid", "invalid config: an enabled config needs a model id") : null),
    });
    await unmount(root);
    const second = await mount(empty);
    await click(second.host, "[data-testid=enabled-background]");
    expect(q<HTMLInputElement>(second.host, "[data-testid=enabled-background]").checked).toBe(false);
    expect(q(second.host, "[data-testid=notice-background]").textContent).toContain("needs a model id");
    expect(second.host.querySelector("[data-testid=notice-background]")!.getAttribute("role")).toBe("alert");
    await unmount(second.root);
  });

  it("lists Ollama's installed models through the port and offers them to pick, never inventing an id", async () => {
    const catalog: CatalogEntry[] = [
      { name: "gemma3:1b", sizeBytes: 814911504, family: "gemma3", parameterSize: "1.3B" },
      { name: "llama3.2:latest", sizeBytes: 2011739019, family: "llama", parameterSize: "3.2B" },
    ];
    const fake = desktopFake({ catalog });
    const { host, root } = await mount(fake);
    const before = q<HTMLInputElement>(host, "[data-testid=model-id-background]").value;
    expect(before).toBe("");
    expect(host.querySelector("[data-testid=catalog-select-background]")).toBeNull();
    await click(host, "[data-testid=catalog-background]");
    expect(fake.calls.modelCatalog).toEqual([[null]]); // the loopback default, not a typed URL
    const selectEl = q<HTMLSelectElement>(host, "[data-testid=catalog-select-background]");
    expect(Array.from(selectEl.options).map((o) => o.value)).toEqual(["", "gemma3:1b", "llama3.2:latest"]);
    expect(selectEl.options[2]!.textContent).toContain("3.2B");
    await select(host, "[data-testid=catalog-select-background]", "llama3.2:latest");
    expect(q<HTMLInputElement>(host, "[data-testid=model-id-background]").value).toBe("llama3.2:latest");
    expect(q(host, "[data-testid=model-slot-background]").textContent).toContain("Unsaved changes");
    await unmount(root);
  });

  it("reports a connection test honestly and only against the saved slot", async () => {
    const fake = desktopFake({
      configs: [dto("background"), dto("agent", { kind: "anthropic", modelId: "claude-3-5-haiku-latest", keyPresent: true })],
      test: { ok: false, message: "anthropic answered HTTP 401: invalid x-api-key", replyPreview: null },
    });
    const { host, root } = await mount(fake);
    const test = q<HTMLButtonElement>(host, "[data-testid=test-agent]");
    expect(test.disabled).toBe(false);
    await click(host, "[data-testid=test-agent]");
    expect(fake.calls.testModelConnection).toEqual([["agent"]]);
    const result = q<HTMLElement>(host, "[data-testid=test-result-agent]");
    expect(result.dataset.ok).toBe("false");
    expect(result.textContent).toContain("HTTP 401");
    // An unsaved edit disables Test: the probe would not test what is on screen.
    await typeInto(host, "[data-testid=model-id-agent]", "claude-3-5-sonnet-latest");
    expect(q<HTMLButtonElement>(host, "[data-testid=test-agent]").disabled).toBe(true);
    await unmount(root);
  });
});

describe("Settings recovery export (guardrail G1)", () => {
  it("reveals the phrase only after the confirm, and removes it from the DOM on dismiss", async () => {
    const fake = desktopFake();
    const { host, root } = await mount(fake);
    expect(host.querySelector("[data-testid=recovery-phrase]")).toBeNull();
    expect(host.textContent).not.toContain(PHRASE);

    await click(host, "[data-testid=recovery-export]");
    expect(host.querySelector("[data-testid=recovery-confirm]")).toBeTruthy();
    expect(host.textContent).not.toContain(PHRASE);
    expect(fake.calls.exportRecoveryPhrase).toBeUndefined();

    // Cancel leaves everything as it was: no phrase was ever fetched.
    await click(host, "[data-testid=recovery-cancel]");
    expect(host.querySelector("[data-testid=recovery-confirm]")).toBeNull();
    expect(fake.calls.exportRecoveryPhrase).toBeUndefined();

    // Reveal: exactly one call, and the value is in the DOM only now.
    await click(host, "[data-testid=recovery-export]");
    await click(host, "[data-testid=recovery-reveal]");
    expect(fake.calls.exportRecoveryPhrase).toEqual([[]]);
    expect(q(host, "[data-testid=recovery-phrase]").textContent).toBe(PHRASE);
    // Never in an attribute, never auto-copied (no clipboard use anywhere), never the disabled fieldset.
    expect(host.innerHTML.match(new RegExp(PHRASE, "g"))?.length).toBe(1);
    expect(host.querySelector("[data-testid=recovery-phrase]")?.closest("fieldset")).toBeNull();

    // Done: gone from the DOM, and the surface is back to the single button.
    await click(host, "[data-testid=recovery-done]");
    expect(host.querySelector("[data-testid=recovery-phrase]")).toBeNull();
    expect(host.textContent).not.toContain(PHRASE);
    expect(host.innerHTML).not.toContain(PHRASE);
    expect(fake.calls.exportRecoveryPhrase).toHaveLength(1);
    await unmount(root);
  });

  it("drops a revealed phrase when the panel is closed or unmounted", async () => {
    const fake = desktopFake();
    const { host, root, closes } = await mount(fake);
    await click(host, "[data-testid=recovery-export]");
    await click(host, "[data-testid=recovery-reveal]");
    expect(host.querySelector("[data-testid=recovery-phrase]")).toBeTruthy();
    await click(host, "[data-testid=settings-close]");
    expect(closes()).toBe(1);
    await unmount(root);
    expect(host.querySelector("[data-testid=recovery-phrase]")).toBeNull();
    expect(host.textContent).not.toContain(PHRASE);
  });

  it("surfaces an export failure without ever showing a phrase", async () => {
    const fake = desktopFake();
    fake.exportRecoveryPhrase = async () => {
      throw new StorageError("undecryptable", "keychain item stet.seed.v1 is missing");
    };
    const { host, root } = await mount(fake);
    await click(host, "[data-testid=recovery-export]");
    await click(host, "[data-testid=recovery-reveal]");
    expect(host.querySelector("[data-testid=recovery-phrase]")).toBeNull();
    expect(q(host, "[data-testid=recovery-error]").textContent).toContain("stet.seed.v1 is missing");
    expect(host.textContent).not.toContain(PHRASE);
    await unmount(root);
  });
});
