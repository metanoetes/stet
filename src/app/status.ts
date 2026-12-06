/**
 * Storage state as the shell sees it. Phase 1, S1: the only state is `memory`.
 * "Saved" / "Local" are deliberately unrepresentable until a `DurableAck` exists (S5);
 * adding them here without that evidence would let the UI claim durability it has not seen.
 */
export type StorageState = { readonly kind: "memory" };

export type StatusLabel = "In memory";

export function statusLabel(_state: StorageState): StatusLabel {
  return "In memory";
}
