// The browser / `vite dev` adapter. Nothing is saved anywhere, and nothing here can say otherwise.
//
// It implements the same `Storage` port, but a write resolves with `{ kind: "memory" }`. It cannot resolve with a
// `DurableAck`: that type is constructible only in `tauri.ts` (private brand). No `localStorage`, no `indexedDB`,
// no key material (PROPOSAL §1). `loadDoc` always answers "nothing stored", so every browser session starts empty.
import type { BurstDto, ChangeMeta, EventsBatch, Identity, LoadedDoc, Storage, WriteAck } from "./port";

const MEMORY: WriteAck = { kind: "memory" };

class MemoryStorage implements Storage {
  /** How many writes were handed over; a test reads it to prove the path ran. Nothing else. */
  writes = 0;

  appendChanges(_change: Uint8Array, _meta: ChangeMeta): Promise<WriteAck> {
    this.writes += 1;
    return Promise.resolve(MEMORY);
  }

  appendEvents(_batch: EventsBatch): Promise<WriteAck> {
    this.writes += 1;
    return Promise.resolve(MEMORY);
  }

  loadDoc(_docId: string): Promise<LoadedDoc> {
    return Promise.resolve({ snapshot: null, changes: [] });
  }

  l2Bursts(_docId: string, _fromTx: number | null = null, _toTx: number | null = null): Promise<BurstDto[]> {
    return Promise.resolve([]);
  }

  ready(): Promise<boolean> {
    return Promise.resolve(true);
  }

  openFailure(): null {
    return null;
  }

  identity(): Promise<Identity | null> {
    return Promise.resolve(null);
  }
}

export function createMemoryStorage(): Storage & { readonly writes: number } {
  return new MemoryStorage();
}

export const memoryStorage: Storage = createMemoryStorage();
