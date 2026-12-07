// Which adapter the app gets. Automatic, and biased to "not durable": only a real Tauri webview
// (`window.__TAURI_INTERNALS__`, injected by the runtime before any app code runs) gets the vault; everything else,
// including a plain browser opening the same bundle, gets memory and a badge that reads "In memory".
import { isTauriHost, tauriStorage } from "./tauri";
import { memoryStorage } from "./memory";
import type { Storage } from "./port";

export type Host = "tauri" | "browser";

export function detectHost(g: typeof globalThis = globalThis): Host {
  return isTauriHost(g) ? "tauri" : "browser";
}

export function selectStorage(g: typeof globalThis = globalThis): Storage {
  return detectHost(g) === "tauri" ? tauriStorage : memoryStorage;
}

export type {
  Storage,
  WriteAck,
  DurableAck,
  ChangeMeta,
  LoadedDoc,
  Identity,
  MemoryAck,
  ApiErrorCode,
  EventsBatch,
  BurstDto,
  BurstCloseReason,
  OpenFailureCode,
  SettingsUnavailableReason,
  ProviderKind,
  ModelConfigId,
  ModelConfig,
  ModelConfigDto,
  ModelConfigIn,
  KeyStatus,
  CatalogEntry,
  TestConnectionResult,
  TraitStatus,
  TasteTraitDto,
  TasteRuleDto,
  TasteSettingsDto,
  TasteEffectiveDto,
  TasteProfileDto,
  TasteWriteResult,
} from "./port";
export { StorageError } from "./port";
export { createMemoryStorage, DESKTOP_ONLY, lineageMethodsOf, settingsMethodsOf } from "./memory";
export type { LineageMethods, SettingsMethods } from "./memory";
export { createTauriStorage } from "./tauri";
