import { describe, expect, it } from "vitest";
import { INITIAL_STORAGE_STATE, reduceStorage, statusLabel, type StorageState } from "./status";
import { createTauriStorage } from "../storage/tauri";
import { DOC_ID, HUMAN_A } from "../automerge/testkit";

describe("statusLabel", () => {
  it("reads 'In memory' for the only Phase-1 state", () => {
    expect(statusLabel({ kind: "memory" })).toBe("In memory");
  });

  it("never claims durability, whatever it is handed", () => {
    // A caller bypassing the type system must still not get "Saved" or "Local".
    const forged = { kind: "durable", ack: { commit_seq: 1 } } as unknown as StorageState;
    expect(statusLabel(forged)).toBe("In memory");
    expect(statusLabel(forged)).not.toMatch(/saved|local/i);
  });

  it("renders every StorageState branch honestly", () => {
    expect(statusLabel({ kind: "memory" })).toBe("In memory");
    expect(statusLabel({ kind: "durable", commitSeq: 1 })).toBe("Saved to this device");
    expect(statusLabel({ kind: "durable", commitSeq: 0 })).toBe("In memory");
    expect(statusLabel({ kind: "durable", commitSeq: -3 })).toBe("In memory");
    expect(statusLabel({ kind: "quarantined" })).toBe("Not saving: a write failed");
    expect(statusLabel({ kind: "undecryptable" })).toBe("Cannot open storage: wrong key");
  });

  it("shows an explicit read-only label during replay that never claims a frontier save and never hides errors", () => {
    expect(statusLabel({ kind: "memory" }, { txId: 3 })).toBe("Replaying tx #3 (read-only)");
    expect(statusLabel({ kind: "durable", commitSeq: 9 }, { txId: 12 })).toBe("Replaying tx #12 (read-only)");
    expect(statusLabel({ kind: "durable", commitSeq: 9 }, { txId: 12 })).not.toMatch(/saved|local/i);
    // Returning to frontier (`null`) restores the honest frontier label.
    expect(statusLabel({ kind: "durable", commitSeq: 9 }, null)).toBe("Saved to this device");
    expect(statusLabel({ kind: "memory" }, null)).toBe("In memory");
    // Absorbing vault errors are never hidden by scrubbing.
    expect(statusLabel({ kind: "quarantined" }, { txId: 4 })).toBe("Not saving: a write failed");
    expect(statusLabel({ kind: "undecryptable" }, { txId: 4 })).toBe("Cannot open storage: wrong key");
  });
});

describe("reduceStorage", () => {
  it("has no path from memory to durable without a real DurableAck, and error states are absorbing", async () => {
    let state = INITIAL_STORAGE_STATE;
    state = reduceStorage(state, { type: "ack", ack: { kind: "memory" } });
    expect(state).toEqual({ kind: "memory" });

    // Mint a real DurableAck via TauriStorage with a mocked IPC response.
    const tauri = createTauriStorage((async () => ({ commitSeq: 5 })) as never);
    const ack5 = await tauri.appendChanges(new Uint8Array([1]), {
      doc_id: DOC_ID,
      hash: "a".repeat(64),
      actor: "11".repeat(16),
      seq: 1,
      author: HUMAN_A,
      am_time_s: 1,
      deps: [],
      ingested_ms: 1,
      heads: [],
      texts: [],
    });
    const tauri3 = createTauriStorage((async () => ({ commitSeq: 3 })) as never);
    const ack3 = await tauri3.appendEvents({ doc_id: DOC_ID, rows: [], births: [], ends: [] });

    state = reduceStorage(state, { type: "ack", ack: ack5 });
    expect(state).toEqual({ kind: "durable", commitSeq: 5 });
    // commitSeq never moves backwards.
    state = reduceStorage(state, { type: "ack", ack: ack3 });
    expect(state).toEqual({ kind: "durable", commitSeq: 5 });
    // A memory ack never clobbers durable or advances commitSeq.
    state = reduceStorage(state, { type: "ack", ack: { kind: "memory" } });
    expect(state).toEqual({ kind: "durable", commitSeq: 5 });

    // Write error transitions to quarantined and is absorbing for the rest of the session.
    const quarantined = reduceStorage(state, { type: "error", code: "write_failed", message: "boom" });
    expect(quarantined).toEqual({ kind: "quarantined" });
    expect(reduceStorage(quarantined, { type: "ack", ack: ack5 })).toEqual({ kind: "quarantined" });

    // Undecryptable is also absorbing.
    const undec = reduceStorage(INITIAL_STORAGE_STATE, { type: "error", code: "undecryptable", message: "wrong key" });
    expect(undec).toEqual({ kind: "undecryptable" });
    expect(reduceStorage(undec, { type: "ack", ack: ack5 })).toEqual({ kind: "undecryptable" });
  });
});
