/**
 * Storage state as the shell sees it, and the pure functions over it.
 *
 * The ONLY way to reach `durable` is `reduceStorage(state, { type: "ack", ack })` with a `DurableAck` in hand.
 * A `MemoryAck` leaves the state alone. There is no "Saved" without an ack and no optimistic label: the editor
 * calls `persistChange` and never touches this state itself; only the write's result does.
 *
 * `quarantined` and `undecryptable` are absorbing. A write that rolled back means the log on disk has a gap, and a
 * later successful write does not close it, so the badge must not go back to "Saved" within this session. Relaunch
 * (which re-derives everything from `am_changes`) is what clears it.
 *
 * Phase 2 replay honesty: while scrubbing past history (`replay !== null`), `statusLabel` shows an explicit
 * read-only replay label that cannot be mistaken for a durable write at the frontier, while never masking an
 * absorbing storage error (`quarantined` / `undecryptable`).
 */
import type { WriteAck } from "../storage/port";

export type StorageState =
  | { readonly kind: "memory" }
  | { readonly kind: "durable"; readonly commitSeq: number }
  | { readonly kind: "quarantined" }
  | { readonly kind: "undecryptable" };

export type StorageEvent =
  | { readonly type: "ack"; readonly ack: WriteAck }
  | { readonly type: "error"; readonly code: "write_failed" | "invalid" | "quarantined" | "undecryptable"; readonly message: string };

export type StatusLabel = "In memory" | "Saved to this device" | "Not saving: a write failed" | "Cannot open storage: wrong key";

export interface ReplayStatus {
  readonly txId: number;
}

export type ReplayLabel = `Replaying tx #${number} (read-only)` | "Replaying history (read-only)";

export const INITIAL_STORAGE_STATE: StorageState = { kind: "memory" };

export function reduceStorage(state: StorageState, event: StorageEvent): StorageState {
  switch (state.kind) {
    case "quarantined":
    case "undecryptable":
      return state; // absorbing
  }
  if (event.type === "error") {
    return event.code === "undecryptable" ? { kind: "undecryptable" } : { kind: "quarantined" };
  }
  const ack = event.ack;
  if (ack.kind !== "durable") return state; // a memory ack saves nothing and changes nothing
  // The queue's commit_seq is monotonic across the vault's life; never let the number go backwards.
  const commitSeq = state.kind === "durable" ? Math.max(state.commitSeq, ack.commitSeq) : ack.commitSeq;
  return { kind: "durable", commitSeq };
}

/**
 * "In memory" until a DurableAck exists, then "Saved to this device". A state that claims `durable` without a
 * real commit sequence number (something bypassing the type system) still reads "In memory": durability is shown
 * only when the evidence travels with the state.
 *
 * When `replay` is non-null (and the vault is not in an error state), returns an explicit read-only replay label
 * that never claims a frontier save.
 */
export function statusLabel(state: StorageState): StatusLabel;
export function statusLabel(state: StorageState, replay: ReplayStatus | null | undefined): StatusLabel | ReplayLabel;
export function statusLabel(state: StorageState, replay?: ReplayStatus | null): StatusLabel | ReplayLabel {
  switch (state.kind) {
    case "quarantined":
      return "Not saving: a write failed";
    case "undecryptable":
      return "Cannot open storage: wrong key";
  }
  if (replay !== null && replay !== undefined) {
    return typeof replay.txId === "number" && Number.isInteger(replay.txId) && replay.txId > 0
      ? `Replaying tx #${replay.txId} (read-only)`
      : "Replaying history (read-only)";
  }
  switch (state.kind) {
    case "durable":
      return typeof state.commitSeq === "number" && Number.isInteger(state.commitSeq) && state.commitSeq > 0
        ? "Saved to this device"
        : "In memory";
    case "memory":
      return "In memory";
  }
}
