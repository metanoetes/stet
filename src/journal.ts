import type { TraceEvent } from "./trace";

export type JournalLoadResult = {
  events: TraceEvent[];
  lastValidSeq: number;
  quarantined: boolean;
  locked?: boolean;
  undecryptable?: boolean;
};

export interface DurableHost {
  list(): Promise<{ id: string; name: string }[]>;
  create(name: string, password: string): Promise<{ id: string; name: string }>;
  open(id: string, password: string): Promise<JournalLoadResult>;
  lock(): Promise<void>;
  append(ev: TraceEvent): Promise<{ ackedSeq: number }>;
}

/**
 * Detect a durable (Tauri) host. Browsers/Vite return false:
 * no persistence, no "Saved"/"Local" status, ever.
 */
export function detectHost(): DurableHost | false {
  const internals = (globalThis as Record<string, unknown>).window as
    | { __TAURI_INTERNALS__?: unknown }
    | undefined;
  if (!internals || !internals.__TAURI_INTERNALS__) return false;
  const invoke = (globalThis as unknown as {
    __TAURI_INTERNALS__: { invoke: (cmd: string, args?: unknown) => Promise<unknown> };
  }).__TAURI_INTERNALS__.invoke;
  return {
    async list(): Promise<{ id: string; name: string }[]> {
      const r = (await invoke("vault_list")) as { vaults: { id: string; name: string }[] };
      return r.vaults;
    },
    async create(name: string, password: string): Promise<{ id: string; name: string }> {
      return (await invoke("vault_create", { name, password })) as { id: string; name: string };
    },
    async open(id: string, password: string): Promise<JournalLoadResult> {
      return (await invoke("vault_open", { id, password })) as JournalLoadResult;
    },
    async lock(): Promise<void> {
      await invoke("vault_lock");
    },
    async append(ev: TraceEvent): Promise<{ ackedSeq: number }> {
      return (await invoke("journal_append", { ev })) as { ackedSeq: number };
    },
  };
}

/**
 * Belt over the editor freeze: while a durable host exists but the
 * vault is not yet ready (create/open/legacy restore), or while the
 * log is quarantined, no event may reach host.append.
 */
export function mayWriteToJournal(opts: { vaultReady: boolean; quarantined: boolean }): boolean {
  return opts.vaultReady && !opts.quarantined;
}

export const VAULT_NAME_MAX = 80;

/**
 * Pure gate-side validation of a new vault name: trimmed, non-empty,
 * at most 80 chars, unique case-insensitively against existing names.
 * Mirrors the Rust `vaults::validate_name`.
 */
export function validateVaultName(
  name: string,
  existingNames: string[]
): { ok: true; name: string } | { ok: false; error: string } {
  const trimmed = name.trim();
  if (trimmed.length === 0) return { ok: false, error: "Name must not be empty." };
  if (trimmed.length > VAULT_NAME_MAX)
    return { ok: false, error: `Name must be at most ${VAULT_NAME_MAX} characters.` };
  const lower = trimmed.toLowerCase();
  if (existingNames.some((n) => n.toLowerCase() === lower))
    return { ok: false, error: `A vault named \u201c${trimmed}\u201d already exists.` };
  return { ok: true, name: trimmed };
}
