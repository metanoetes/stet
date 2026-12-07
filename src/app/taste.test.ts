// @vitest-environment jsdom
// The taste panel (Phase 3 slice B2): read-only with an honest reason in the browser, every write through the port and
// re-read afterwards, the reset confirm says what reset does NOT do, and no evidence id ever reaches the DOM.
import { createElement } from "react";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { beforeAll, describe, expect, it } from "vitest";
import { createMemoryStorage, marginMethodsOf } from "../storage/memory";
import type { DocTasteScope, TraitState } from "../core/taste/compose";
import type { Storage, TasteProfileDto, TasteRuleDto, TasteTraitDto, TasteWriteResult } from "../storage/port";
import { StorageError } from "../storage/port";
import { composeTasteContext } from "../core/taste/compose";
import { Settings } from "./Settings";
import { Taste } from "./Taste";

const DOC = "d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0";
const LINEAGE_A = "lin_4010_4095_1";
const LINEAGE_B = "lin_4100_4120_2";

beforeAll(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
});

function traitDto(id: number, over: Partial<TasteTraitDto> = {}): TasteTraitDto {
  return {
    traitId: id,
    scope: "global",
    docId: null,
    statement: `trait statement ${id}`,
    evidence: { lineageIds: [LINEAGE_A, LINEAGE_B], txRanges: [[4010, 4095], [4100, 4120]] },
    evidenceCount: 2,
    observedMs: 1000 + id,
    weight: 1,
    state: "active",
    stateMs: null,
    modelId: "llama3.2:latest",
    status: "in_context",
    ...over,
  };
}

function ruleDto(id: number, over: Partial<TasteRuleDto> = {}): TasteRuleDto {
  return { ruleId: id, scope: "global", docId: null, text: `rule text ${id}`, priority: 0, createdMs: id, retiredMs: null, live: true, ...over };
}

interface Fake extends Storage {
  calls: { name: string; args: unknown[] }[];
  state: TasteProfileDto;
}

/** A desktop-shaped storage whose taste methods behave like the Rust vault's, in memory, and record every call. */
function desktopFake(init: { traits?: TasteTraitDto[]; rules?: TasteRuleDto[]; scope?: DocTasteScope; omitted?: number; failWith?: StorageError } = {}): Fake {
  const base = createMemoryStorage();
  const calls: Fake["calls"] = [];
  const state: TasteProfileDto = {
    traits: init.traits ?? [],
    rules: init.rules ?? [],
    settings: { docId: DOC, docScope: init.scope ?? "global", globalResetAtMs: null, docResetAtMs: null, vaultOnly: false },
    effective: { traits: [], rules: [], negative: [], omitted: init.omitted ?? 0, omittedIds: [] },
  };
  const recompute = () => {
    state.effective.traits = state.traits.filter((t) => t.status === "in_context").map((t) => ({ traitId: t.traitId, statement: t.statement, pinned: t.state === "pinned" }));
    state.effective.rules = state.rules.filter((r) => r.live).map((r) => ({ ruleId: r.ruleId, text: r.text, priority: r.priority }));
  };
  recompute();
  const rec = (name: string, ...args: unknown[]) => calls.push({ name, args });
  const done = (changed: boolean): TasteWriteResult => ({ changed, commitSeq: changed ? 7 : null });
  const fake: Fake = {
    calls,
    state,
    appendChanges: (c, m) => base.appendChanges(c, m),
    appendEvents: (b) => base.appendEvents(b),
    loadDoc: (d) => base.loadDoc(d),
    l2Bursts: (d, a, b) => base.l2Bursts(d, a, b),
    ready: () => base.ready(),
    openFailure: () => base.openFailure(),
    identity: async () => ({ humanPubkey: "aa".repeat(32), agentPubkey: "bb".repeat(32), defaultDocId: DOC }),
    settingsUnavailableReason: async () => null,
    modelConfigs: async () => [],
    setModelConfig: (c) => base.setModelConfig(c),
    setModelKey: (i, k) => base.setModelKey(i, k),
    modelKeyStatus: (i) => base.modelKeyStatus(i),
    clearModelKey: (i) => base.clearModelKey(i),
    modelCatalog: (u) => base.modelCatalog(u),
    testModelConnection: (i) => base.testModelConnection(i),
    exportRecoveryPhrase: () => base.exportRecoveryPhrase(),
    tasteProfile: async (docId) => {
      rec("tasteProfile", docId);
      return structuredClone(state);
    },
    tasteSetTraitState: async (docId, traitId, to: TraitState) => {
      rec("tasteSetTraitState", docId, traitId, to);
      if (init.failWith) throw init.failWith;
      const t = state.traits.find((x) => x.traitId === traitId);
      if (!t || t.state === to) return done(false);
      t.state = to;
      t.stateMs = to === "active" ? null : 5;
      t.status = to === "muted" ? "muted" : "in_context";
      recompute();
      return done(true);
    },
    tasteAddRule: async (docId, scope, text, priority) => {
      rec("tasteAddRule", docId, scope, text, priority);
      if (init.failWith) throw init.failWith;
      state.rules.push(ruleDto(state.rules.length + 1, { scope, text: text.trim(), priority, docId: scope === "document" ? docId : null }));
      recompute();
      return done(true);
    },
    tasteRetireRule: async (ruleId) => {
      rec("tasteRetireRule", ruleId);
      const r = state.rules.find((x) => x.ruleId === ruleId);
      if (!r || !r.live) return done(false);
      r.live = false;
      r.retiredMs = 9;
      recompute();
      return done(true);
    },
    tasteReset: async (scope, docId) => {
      rec("tasteReset", scope, docId);
      for (const t of state.traits) if (t.state !== "muted" && (scope === "global" ? t.scope === "global" : t.scope === "document")) t.status = "set_aside";
      recompute();
      return done(true);
    },
    docSetTasteScope: async (docId, scope) => {
      rec("docSetTasteScope", docId, scope);
      if (state.settings.docScope === scope) return done(false);
      state.settings.docScope = scope;
      return done(true);
    },
    docSetVaultOnly: async (docId, vaultOnly) => {
      rec("docSetVaultOnly", docId, vaultOnly);
      if (state.settings.vaultOnly === vaultOnly) return done(false);
      state.settings.vaultOnly = vaultOnly;
      return done(true);
    },
    // Ghost View's reads (slice C): the taste panel does not use them.
    lineageForNode: (d, n) => base.lineageForNode(d, n),
    lineageIndex: (d) => base.lineageIndex(d),
    lineageParagraphMap: (d) => base.lineageParagraphMap(d),
    ...marginMethodsOf(base),
  };
  return fake;
}

async function mount(el: ReturnType<typeof createElement>) {
  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  await act(async () => {
    root.render(el);
  });
  await settle();
  return { host, root };
}

async function settle() {
  await act(async () => {
    for (let i = 0; i < 6; i++) await new Promise((r) => setTimeout(r, 2));
  });
}

async function unmount(root: ReturnType<typeof createRoot>, host: HTMLElement) {
  await act(async () => root.unmount());
  host.remove();
}

const q = <T extends Element>(host: HTMLElement, sel: string): T => {
  const el = host.querySelector<T>(sel);
  if (!el) throw new Error(`missing ${sel}`);
  return el;
};
const has = (host: HTMLElement, sel: string) => host.querySelector(sel) !== null;

async function click(host: HTMLElement, testid: string) {
  const el = q<HTMLButtonElement>(host, `[data-testid="${testid}"]`);
  await act(async () => el.click());
  await settle();
}

async function type(host: HTMLElement, testid: string, value: string) {
  const el = q<HTMLInputElement>(host, `[data-testid="${testid}"]`);
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    setter.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

describe("Taste panel: browser dev build", () => {
  it("renders read-only with the honest reason, every control disabled, and asks the store for nothing", async () => {
    const mem = createMemoryStorage();
    const { host, root } = await mount(createElement(Taste, { storage: mem }));
    expect(q(host, "[data-testid=taste-panel]").getAttribute("data-read-only")).toBe("true");
    expect(q(host, "[data-testid=taste-unavailable-reason]").textContent).toContain("Desktop only");
    expect(q<HTMLFieldSetElement>(host, "[data-testid=taste-body]").disabled).toBe(true);
    for (const b of host.querySelectorAll<HTMLButtonElement>("[data-testid=taste-body] button")) {
      expect(b.matches(":disabled"), b.textContent ?? "").toBe(true);
    }
    expect(has(host, "[data-testid=taste-no-traits]")).toBe(true);
    await unmount(root, host);
  });

  it("is reachable from Settings, and adds no enabled control to the browser's Settings", async () => {
    const mem = createMemoryStorage();
    const { host, root } = await mount(createElement(Settings, { storage: mem, onClose: () => undefined }));
    const panel = q(host, "[data-testid=settings-taste] [data-testid=taste-panel]");
    expect(panel.getAttribute("data-read-only")).toBe("true");
    const enabled = [...panel.querySelectorAll<HTMLButtonElement>("button")].filter((b) => !b.matches(":disabled"));
    expect(enabled).toEqual([]);
    await unmount(root, host);
  });

  it("inside a desktop Settings it is live", async () => {
    const fake = desktopFake({ traits: [traitDto(1)] });
    const { host, root } = await mount(createElement(Settings, { storage: fake, onClose: () => undefined }));
    expect(q(host, "[data-testid=settings-taste] [data-testid=taste-panel]").getAttribute("data-read-only")).toBe("false");
    expect(has(host, "[data-testid=trait-1]")).toBe(true);
    await unmount(root, host);
  });
});

describe("Taste panel: desktop", () => {
  const seeded = () =>
    desktopFake({
      traits: [
        traitDto(1, { state: "pinned", stateMs: 3 }),
        traitDto(2),
        traitDto(3, { state: "muted", stateMs: 4, status: "muted", evidenceCount: 1 }),
        traitDto(4, { status: "set_aside" }),
      ],
      rules: [ruleDto(1, { text: "third person only", priority: 5 }), ruleDto(2, { text: "old rule", live: false, retiredMs: 9 })],
      omitted: 3,
    });

  it("lists traits with their state and evidence count, and never an evidence id or a link", async () => {
    const fake = seeded();
    const { host, root } = await mount(createElement(Taste, { storage: fake }));
    expect(q(host, "[data-testid=taste-panel]").getAttribute("data-read-only")).toBe("false");
    expect(has(host, "[data-testid=taste-unavailable-reason]")).toBe(false);

    expect(q(host, "[data-testid=trait-state-1]").textContent).toBe("pinned");
    expect(q(host, "[data-testid=trait-state-2]").textContent).toBe("active");
    expect(q(host, "[data-testid=trait-state-3]").textContent).toBe("muted");
    expect(q(host, "[data-testid=trait-evidence-1]").textContent).toBe("Evidence: 2 records");
    expect(q(host, "[data-testid=trait-evidence-3]").textContent).toBe("Evidence: 1 record");
    expect(q(host, "[data-testid=trait-4]").getAttribute("data-status")).toBe("set_aside");
    expect(q(host, "[data-testid=trait-4]").textContent).toContain("set aside by a reset");
    expect(q(host, "[data-testid=trait-3]").textContent).toContain("do not conclude");
    expect(q(host, "[data-testid=taste-omitted]").textContent).toBe("omitted 3");

    // Ghost View is slice C: the pointers are in the data, and nowhere in the page.
    expect(host.innerHTML).not.toContain(LINEAGE_A);
    expect(host.innerHTML).not.toContain(LINEAGE_B);
    expect(host.querySelectorAll("a, [href], [role=link]").length).toBe(0);
    // the in-context traits lead, in the order the agent reads them
    const order = [...host.querySelectorAll("[data-testid=taste-traits] > li")].map((li) => li.getAttribute("data-testid"));
    expect(order).toEqual(["trait-1", "trait-2", "trait-3", "trait-4"]);
    await unmount(root, host);
  });

  it("pin, mute and unmute go through the port with the document and re-read", async () => {
    const fake = seeded();
    const { host, root } = await mount(createElement(Taste, { storage: fake }));
    const before = fake.calls.filter((c) => c.name === "tasteProfile").length;

    await click(host, "pin-2");
    expect(fake.calls.find((c) => c.name === "tasteSetTraitState")?.args).toEqual([DOC, 2, "pinned"]);
    expect(q(host, "[data-testid=trait-state-2]").textContent).toBe("pinned");
    expect(has(host, "[data-testid=unpin-2]")).toBe(true);
    expect(fake.calls.filter((c) => c.name === "tasteProfile").length).toBe(before + 1);
    expect(q(host, "[data-testid=taste-notice]").textContent).toBe("Pinned.");

    await click(host, "mute-2");
    expect(fake.calls.at(-2)?.args).toEqual([DOC, 2, "muted"]);
    expect(q(host, "[data-testid=trait-2]").getAttribute("data-status")).toBe("muted");

    await click(host, "unmute-3");
    expect(fake.calls.filter((c) => c.name === "tasteSetTraitState").at(-1)?.args).toEqual([DOC, 3, "active"]);
    expect(q(host, "[data-testid=trait-state-3]").textContent).toBe("active");

    await click(host, "unpin-1");
    expect(q(host, "[data-testid=trait-state-1]").textContent).toBe("active");
    await unmount(root, host);
  });

  it("says 'Nothing to change.' when the vault wrote nothing, rather than claiming a save", async () => {
    const fake = seeded();
    const { host, root } = await mount(createElement(Taste, { storage: fake }));
    // The vault already has this document at `global`; asking for `global` again writes nothing and answers changed:false.
    const select = q<HTMLSelectElement>(host, "[data-testid=taste-scope]");
    await act(async () => {
      select.value = "global";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await settle();
    expect(fake.calls.find((c) => c.name === "docSetTasteScope")?.args).toEqual([DOC, "global"]);
    expect(q(host, "[data-testid=taste-notice]").textContent).toBe("Nothing to change.");
    // ...and a real change is reported as one.
    await act(async () => {
      select.value = "document_only";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await settle();
    expect(q(host, "[data-testid=taste-notice]").textContent).toBe("Scope saved.");
    await unmount(root, host);
  });

  it("shows an error from the vault, and re-reads so the page shows what is stored", async () => {
    const fake = desktopFake({ traits: [traitDto(1)], failWith: new StorageError("invalid", "trait 1 belongs to a different scope than this document's profile") });
    const { host, root } = await mount(createElement(Taste, { storage: fake }));
    const reads = fake.calls.filter((c) => c.name === "tasteProfile").length;
    await click(host, "mute-1");
    expect(q(host, "[data-testid=taste-notice]").getAttribute("role")).toBe("alert");
    expect(q(host, "[data-testid=taste-notice]").textContent).toContain("different scope");
    expect(q(host, "[data-testid=trait-state-1]").textContent).toBe("active");
    expect(fake.calls.filter((c) => c.name === "tasteProfile").length).toBe(reads + 1);
    await unmount(root, host);
  });

  it("adds a rule with its priority and scope, and retires one softly (it stays listed as retired)", async () => {
    const fake = seeded();
    const { host, root } = await mount(createElement(Taste, { storage: fake }));
    expect(has(host, "[data-testid=rule-1]")).toBe(true);
    expect(has(host, "[data-testid=rule-2]")).toBe(false); // retired: not in the live list...
    expect(q(host, "[data-testid=retired-rule-2]").textContent).toBe("old rule"); // ...but still shown

    await click(host, "rule-add"); // empty text
    expect(q(host, "[data-testid=taste-notice]").textContent).toBe("Write the rule first.");
    expect(fake.calls.some((c) => c.name === "tasteAddRule")).toBe(false);

    await type(host, "rule-text", "  no em-dashes ");
    await type(host, "rule-priority", "7");
    const scope = q<HTMLSelectElement>(host, "[data-testid=rule-scope]");
    await act(async () => {
      scope.value = "document";
      scope.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await click(host, "rule-add");
    expect(fake.calls.find((c) => c.name === "tasteAddRule")?.args).toEqual([DOC, "document", "  no em-dashes ", 7]);
    expect(q(host, "[data-testid=rule-3]").textContent).toContain("no em-dashes");
    expect(q<HTMLInputElement>(host, "[data-testid=rule-text]").value).toBe("");

    await click(host, "retire-1");
    expect(fake.calls.find((c) => c.name === "tasteRetireRule")?.args).toEqual([1]);
    expect(has(host, "[data-testid=rule-1]")).toBe(false);
    expect(q(host, "[data-testid=retired-rule-1]").textContent).toBe("third person only");
    await unmount(root, host);
  });

  it("rejects a non-integer priority before asking the vault", async () => {
    const fake = seeded();
    const { host, root } = await mount(createElement(Taste, { storage: fake }));
    await type(host, "rule-text", "x");
    await type(host, "rule-priority", "1.5");
    await click(host, "rule-add");
    expect(q(host, "[data-testid=taste-notice]").textContent).toContain("whole number");
    expect(fake.calls.some((c) => c.name === "tasteAddRule")).toBe(false);
    await unmount(root, host);
  });

  it("records the vault-only promise, and says what it covers", async () => {
    const fake = seeded();
    const { host, root } = await mount(createElement(Taste, { storage: fake }));
    const toggle = q<HTMLInputElement>(host, "[data-testid=vault-only-toggle]");
    expect(toggle.checked).toBe(false);
    expect(has(host, "[data-testid=vault-only-note]")).toBe(false);

    // React wires a checkbox's onChange to `click`, not to a synthetic `change`.
    await act(async () => {
      toggle.click();
    });
    await settle();
    expect(fake.calls.find((c) => c.name === "docSetVaultOnly")?.args).toEqual([DOC, true]);
    expect(q<HTMLInputElement>(host, "[data-testid=vault-only-toggle]").checked).toBe(true);
    expect(q(host, "[data-testid=vault-only-note]").textContent).toContain("no Hermes turns");

    // The promise is reversible — it is the author's, not the app's.
    await act(async () => {
      q<HTMLInputElement>(host, "[data-testid=vault-only-toggle]").click();
    });
    await settle();
    expect(fake.calls.filter((c) => c.name === "docSetVaultOnly").at(-1)?.args).toEqual([DOC, false]);
    expect(q(host, "[data-testid=taste-notice]").textContent).toBe("Vault-only turned off for this document.");
    expect(has(host, "[data-testid=vault-only-note]")).toBe(false);
    expect(q<HTMLInputElement>(host, "[data-testid=vault-only-toggle]").checked).toBe(false);
    await unmount(root, host);
  });

  it("sets the document's scope through the port, and says what excluded means", async () => {
    const fake = seeded();
    const { host, root } = await mount(createElement(Taste, { storage: fake }));
    expect(q<HTMLSelectElement>(host, "[data-testid=taste-scope]").value).toBe("global");
    expect(has(host, "[data-testid=taste-excluded-note]")).toBe(false);
    const select = q<HTMLSelectElement>(host, "[data-testid=taste-scope]");
    await act(async () => {
      select.value = "excluded";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await settle();
    expect(fake.calls.find((c) => c.name === "docSetTasteScope")?.args).toEqual([DOC, "excluded"]);
    expect(q<HTMLSelectElement>(host, "[data-testid=taste-scope]").value).toBe("excluded");
    expect(q(host, "[data-testid=taste-excluded-note]").textContent).toContain("none of it is sent to a model");
    await unmount(root, host);
  });

  it("Reset profile: the confirm says plainly what reset does not do, cancel writes nothing, confirm moves a watermark", async () => {
    const fake = seeded();
    const { host, root } = await mount(createElement(Taste, { storage: fake }));

    await click(host, "reset-global");
    const explainer = q(host, "[data-testid=reset-explainer]").textContent ?? "";
    expect(explainer).toMatch(/your edit history and Ghost View evidence are untouched/i);
    expect(explainer).toContain("does not delete anything");
    expect(explainer).toContain("traits you muted stay muted");
    expect(explainer).toContain("Author Rules");
    expect(fake.calls.some((c) => c.name === "tasteReset"), "no reset before the confirm").toBe(false);

    await click(host, "reset-cancel");
    expect(has(host, "[data-testid=reset-confirm]")).toBe(false);
    expect(fake.calls.some((c) => c.name === "tasteReset")).toBe(false);

    await click(host, "reset-global");
    await click(host, "reset-go");
    expect(fake.calls.find((c) => c.name === "tasteReset")?.args).toEqual(["global", undefined]);
    expect(q(host, "[data-testid=taste-notice]").textContent).toContain("Nothing was deleted");
    // the panel re-read: global traits are shown as set aside, still listed with their evidence
    expect(q(host, "[data-testid=trait-2]").getAttribute("data-status")).toBe("set_aside");
    expect(q(host, "[data-testid=trait-evidence-2]").textContent).toBe("Evidence: 2 records");
    expect(has(host, "[data-testid=trait-3]")).toBe(true);

    await click(host, "reset-document");
    expect(q(host, "[data-testid=reset-confirm]").getAttribute("data-kind")).toBe("document");
    await click(host, "reset-go");
    expect(fake.calls.filter((c) => c.name === "tasteReset").at(-1)?.args).toEqual(["document", DOC]);
    await unmount(root, host);
  });

  it("the profile DTO is a valid input to composeTasteContext, and TypeScript agrees with the Rust `effective` it came with", () => {
    // What slice C's context preview does: read `tasteProfile`, pass its arrays straight to the composer, with `nowMs`
    // supplied by the caller (the composer has no clock).
    // A profile exactly as `taste_profile` answers it, with `effective` written out by hand from docs/taste-profile.md
    // §3/§6 (not derived from either implementation): a global watermark at 600 sets trait 4 (observed 500) aside; the
    // pinned trait leads although the lighter; the muted one is negative only; the retired rule is out.
    const p: TasteProfileDto = {
      traits: [
        traitDto(2, { weight: 2, observedMs: 1002 }),
        traitDto(1, { state: "pinned", stateMs: 3, observedMs: 1001 }),
        traitDto(3, { state: "muted", stateMs: 4, status: "muted", observedMs: 1003 }),
        traitDto(4, { observedMs: 500, status: "set_aside" }),
      ],
      rules: [ruleDto(1, { text: "third person only", priority: 5 }), ruleDto(2, { text: "old rule", live: false, retiredMs: 9 })],
      settings: { docId: DOC, docScope: "global", globalResetAtMs: 600, docResetAtMs: null, vaultOnly: false },
      effective: {
        traits: [
          { traitId: 1, statement: "trait statement 1", pinned: true },
          { traitId: 2, statement: "trait statement 2", pinned: false },
        ],
        rules: [{ ruleId: 1, text: "third person only", priority: 5 }],
        negative: [{ traitId: 3, statement: "trait statement 3" }],
        omitted: 0,
        omittedIds: [],
      },
    };
    // What slice C's context preview does: pass the DTO's arrays straight to the composer, `nowMs` supplied by the caller.
    const ctx = composeTasteContext(
      { docId: p.settings.docId, globalResetAt: p.settings.globalResetAtMs, docResetAt: p.settings.docResetAtMs },
      p.traits,
      p.rules,
      p.settings.docScope,
      5_000,
    );
    expect(ctx.positive).toEqual([...p.effective.traits.map((t) => t.statement), ...p.effective.rules.map((r) => r.text)]);
    expect(ctx.negative).toEqual(p.effective.negative.map((n) => `do not conclude: ${n.statement}`));
    expect(ctx.omitted).toBe(p.effective.omitted);
    expect(ctx.positive).not.toContain("trait statement 3"); // muted: never positive
    expect(ctx.positive).not.toContain("trait statement 4"); // observed at or before the watermark
    expect(ctx.positive).not.toContain("old rule"); // retired
  });

  it("an empty profile says so honestly and still offers rules", async () => {
    const fake = desktopFake();
    const { host, root } = await mount(createElement(Taste, { storage: fake }));
    expect(q(host, "[data-testid=taste-no-traits]").textContent).toContain("Nothing has been concluded");
    expect(has(host, "[data-testid=taste-no-rules]")).toBe(true);
    expect(q<HTMLButtonElement>(host, "[data-testid=rule-add]").disabled).toBe(false);
    await unmount(root, host);
  });
});
