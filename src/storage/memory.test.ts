// Storage port barrier tests: `memory.ts` cannot construct a `DurableAck`, and has no path to "Saved to this device".
import { describe, expect, it } from "vitest";
import { INITIAL_STORAGE_STATE, reduceStorage, statusLabel } from "../app/status";
import { DOC_ID, HUMAN_A } from "../automerge/testkit";
import { createMemoryStorage, DESKTOP_ONLY } from "./memory";
import type { ChangeMeta, DurableAck, EventsBatch } from "./port";
import { StorageError } from "./port";

const SAMPLE_META: ChangeMeta = {
  doc_id: DOC_ID,
  hash: "a".repeat(64),
  actor: "11".repeat(16),
  seq: 1,
  author: HUMAN_A,
  am_time_s: 1_700_000_000,
  deps: [],
  ingested_ms: 1_000,
  heads: [],
  texts: [],
};

const EMPTY_BATCH: EventsBatch = {
  doc_id: DOC_ID,
  rows: [],
  births: [],
  ends: [],
};

describe("DurableAck type barrier & memory adapter", () => {
  it("prevents forging a DurableAck outside storage/tauri.ts at compile time", () => {
    // Deliberate compile_fail check: `DURABLE` is a private `unique symbol` in `storage/tauri.ts`.
    // Omitting `__brand` or supplying any other symbol fails `tsc --noEmit`.
    // @ts-expect-error deliberate: DurableAck requires the private brand from storage/tauri.ts
    const unbranded: DurableAck = { kind: "durable", commitSeq: 1 };
    const localSym: unique symbol = Symbol("DurableAck");
    // @ts-expect-error deliberate: a locally minted unique symbol is incompatible with tauri.ts's private DURABLE symbol
    const wrongBrand: DurableAck = { kind: "durable", commitSeq: 1, __brand: localSym };

    expect(unbranded.kind).toBe("durable");
    expect(wrongBrand.kind).toBe("durable");
  });

  it("memory adapter resolves writes with { kind: 'memory' } and never transitions the badge to durable", async () => {
    const mem = createMemoryStorage();
    expect(await mem.ready()).toBe(true);
    expect(mem.openFailure()).toBeNull();
    expect(await mem.identity()).toBeNull();
    expect(await mem.loadDoc(DOC_ID)).toEqual({ snapshot: null, changes: [] });

    const ack1 = await mem.appendChanges(new Uint8Array([1, 2, 3]), SAMPLE_META);
    const ack2 = await mem.appendEvents(EMPTY_BATCH);
    expect(mem.writes).toBe(2);
    expect(ack1).toEqual({ kind: "memory" });
    expect(ack2).toEqual({ kind: "memory" });

    // Feed every memory ack through the shell's reducer: state stays `memory` and badge stays "In memory".
    let state = INITIAL_STORAGE_STATE;
    state = reduceStorage(state, { type: "ack", ack: ack1 });
    state = reduceStorage(state, { type: "ack", ack: ack2 });
    expect(state).toEqual({ kind: "memory" });
    expect(statusLabel(state)).toBe("In memory");
  });

  it("refuses every privileged Settings action with the honest desktop-only reason and never resolves a key or a phrase", async () => {
    const mem = createMemoryStorage();
    expect(await mem.settingsUnavailableReason()).toBe("desktop_only");
    expect(await mem.modelConfigs()).toEqual([]);
    const KEY = "sk-tes...-FAKE-0123456789";
    await expect(mem.setModelConfig({ config_id: "agent", kind: "anthropic", base_url: null, model_id: "m", enabled: true, updated_ms: 1 })).rejects.toBe(DESKTOP_ONLY);
    await expect(mem.setModelKey("agent", KEY)).rejects.toBe(DESKTOP_ONLY);
    await expect(mem.modelKeyStatus("agent")).rejects.toBe(DESKTOP_ONLY);
    await expect(mem.clearModelKey("agent")).rejects.toBe(DESKTOP_ONLY);
    await expect(mem.modelCatalog(null)).rejects.toBe(DESKTOP_ONLY);
    await expect(mem.testModelConnection("agent")).rejects.toBe(DESKTOP_ONLY);
    await expect(mem.exportRecoveryPhrase()).rejects.toBe(DESKTOP_ONLY);
    expect(DESKTOP_ONLY).toBeInstanceOf(StorageError);
    expect(DESKTOP_ONLY.code).toBe("invalid");
    expect(DESKTOP_ONLY.message).toMatch(/desktop only/);
    expect(DESKTOP_ONLY.message).not.toContain(KEY);
    // Nothing was written, and the badge vocabulary is untouched.
    expect(mem.writes).toBe(0);
    expect(statusLabel(INITIAL_STORAGE_STATE)).toBe("In memory");
    // The memory adapter never keeps anything a Settings call could have returned: there was nothing to return.
    expect(Object.keys(mem).filter((k) => /key|phrase|catalog/i.test(k))).toEqual([]);
  });
});
