import { describe, expect, it } from "vitest";
import { mayWriteToJournal, validateVaultName } from "./journal";

describe("mayWriteToJournal", () => {
  it("writes only when the vault is ready and the log is clean", () => {
    expect(mayWriteToJournal({ vaultReady: true, quarantined: false })).toBe(true);
  });

  it("never writes before the vault is ready (gate up)", () => {
    expect(mayWriteToJournal({ vaultReady: false, quarantined: false })).toBe(false);
  });

  it("never writes while quarantined, even after Return to now", () => {
    expect(mayWriteToJournal({ vaultReady: true, quarantined: true })).toBe(false);
  });

  it("never writes when both blocked", () => {
    expect(mayWriteToJournal({ vaultReady: false, quarantined: true })).toBe(false);
  });
});

describe("validateVaultName", () => {
  it("trims and accepts a fresh name", () => {
    expect(validateVaultName("  Essays ", ["Novel"])).toEqual({ ok: true, name: "Essays" });
  });

  it("refuses an empty or whitespace-only name", () => {
    expect(validateVaultName("", []).ok).toBe(false);
    expect(validateVaultName("   ", []).ok).toBe(false);
  });

  it("refuses a duplicate name case-insensitively", () => {
    const r = validateVaultName("essays", ["Essays"]);
    expect(r.ok).toBe(false);
  });

  it("refuses names over 80 characters", () => {
    expect(validateVaultName("x".repeat(81), []).ok).toBe(false);
    expect(validateVaultName("x".repeat(80), []).ok).toBe(true);
  });
});
