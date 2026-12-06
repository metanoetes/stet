import { describe, expect, it } from "vitest";
import { statusLabel, type StorageState } from "./status";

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
});
