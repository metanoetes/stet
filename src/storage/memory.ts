// The browser / `vite dev` adapter. Nothing is saved anywhere, and nothing here can say otherwise.
//
// It implements the same `Storage` port, but a write resolves with `{ kind: "memory" }`. It cannot resolve with a
// `DurableAck`: that type is constructible only in `tauri.ts` (private brand). No `localStorage`, no `indexedDB`,
// no key material (PROPOSAL §1). `loadDoc` always answers "nothing stored", so every browser session starts empty.
//
// Settings (Phase 3): the browser has no keychain, no store and no transport, so every privileged action is
// refused with the honest reason `desktop_only`. The panel still renders (it must, so the surface is visible in
// `npm run dev`), but each control is disabled and names the reason.
import type {
  BurstDto,
  CatalogEntry,
  ChangeMeta,
  EventsBatch,
  Identity,
  KeyStatus,
  LoadedDoc,
  ModelConfigDto,
  ModelConfigId,
  ModelConfigIn,
  SettingsUnavailableReason,
  Storage,
  TestConnectionResult,
  WriteAck,
} from "./port";
import { StorageError } from "./port";

const MEMORY: WriteAck = { kind: "memory" };

/** What every privileged Settings action answers in the browser. Never a key, never a phrase. */
export const DESKTOP_ONLY = Object.freeze(
  new StorageError("invalid", "desktop only: there is no keychain, no store and no network transport in the browser"),
);

function desktopOnly<T>(): Promise<T> {
  return Promise.reject(DESKTOP_ONLY);
}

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

  settingsUnavailableReason(): Promise<SettingsUnavailableReason | null> {
    return Promise.resolve("desktop_only");
  }

  modelConfigs(): Promise<ModelConfigDto[]> {
    return Promise.resolve([]);
  }

  setModelConfig(_cfg: ModelConfigIn): Promise<WriteAck> {
    return desktopOnly();
  }

  setModelKey(_configId: ModelConfigId, _key: string): Promise<void> {
    return desktopOnly();
  }

  modelKeyStatus(_configId: ModelConfigId): Promise<KeyStatus> {
    return desktopOnly();
  }

  clearModelKey(_configId: ModelConfigId): Promise<void> {
    return desktopOnly();
  }

  modelCatalog(_baseUrl: string | null): Promise<CatalogEntry[]> {
    return desktopOnly();
  }

  testModelConnection(_configId: ModelConfigId): Promise<TestConnectionResult> {
    return desktopOnly();
  }

  exportRecoveryPhrase(): Promise<string> {
    return desktopOnly();
  }
}

export function createMemoryStorage(): Storage & { readonly writes: number } {
  return new MemoryStorage();
}

export const memoryStorage: Storage = createMemoryStorage();

/** The Settings methods of the `Storage` port, for tests that build a storage fake by hand. */
export type SettingsMethods = Pick<
  Storage,
  | "settingsUnavailableReason"
  | "modelConfigs"
  | "setModelConfig"
  | "setModelKey"
  | "modelKeyStatus"
  | "clearModelKey"
  | "modelCatalog"
  | "testModelConnection"
  | "exportRecoveryPhrase"
>;

/**
 * The Settings half of `s`, bound, so an object-literal storage fake in a test can spread it
 * (`{ ...fake, ...settingsMethodsOf(memoryStorage) }`) instead of restating nine methods it never calls.
 */
export function settingsMethodsOf(s: Storage): SettingsMethods {
  return {
    settingsUnavailableReason: () => s.settingsUnavailableReason(),
    modelConfigs: () => s.modelConfigs(),
    setModelConfig: (cfg) => s.setModelConfig(cfg),
    setModelKey: (configId, key) => s.setModelKey(configId, key),
    modelKeyStatus: (configId) => s.modelKeyStatus(configId),
    clearModelKey: (configId) => s.clearModelKey(configId),
    modelCatalog: (baseUrl) => s.modelCatalog(baseUrl),
    testModelConnection: (configId) => s.testModelConnection(configId),
    exportRecoveryPhrase: () => s.exportRecoveryPhrase(),
  };
}
