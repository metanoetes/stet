// The browser / `vite dev` adapter. Nothing is saved anywhere, and nothing here can say otherwise.
//
// It implements the same `Storage` port, but a write resolves with `{ kind: "memory" }`. It cannot resolve with a
// `DurableAck`: that type is constructible only in `tauri.ts` (private brand). No `localStorage`, no `indexedDB`,
// no key material (PROPOSAL §1). `loadDoc` always answers "nothing stored", so every browser session starts empty.
//
// Settings (Phase 3): the browser has no keychain, no store and no transport, so every privileged action is
// refused with the honest reason `desktop_only`. The panel still renders (it must, so the surface is visible in
// `npm run dev`), but each control is disabled and names the reason.
import { SUMMONED_SESSION } from "../core/agent/modes";
import type {
  AgentMode,
  AgentPassResult,
  AgentSessionView,
  AgentSnapshot,
  AgentSweepResult,
  BurstDto,
  CatalogEntry,
  ChangeMeta,
  EventsBatch,
  Identity,
  KeyStatus,
  LineageForNodeDto,
  LineageMilestoneDto,
  LoadedDoc,
  MarginWriteResult,
  ModelConfigDto,
  ModelConfigId,
  ModelConfigIn,
  ParagraphMarkDto,
  ProposalCreateReq,
  ProposalDto,
  ProposalRecomputeReq,
  ProposalRequestReq,
  ProposalResolveReq,
  RecipeName,
  ThreadDto,
  SettingsUnavailableReason,
  Storage,
  TasteProfileDto,
  TasteWriteResult,
  TestConnectionResult,
  WriteAck,
} from "./port";
import { StorageError } from "./port";
import type { DocTasteScope, TasteScope, TraitState } from "../core/taste/compose";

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

  // Ghost View (Phase 3 C): nothing is stored in the browser, so there is no lineage; an honest empty answer.
  lineageForNode(_docId: string, nodeId: string): Promise<LineageForNodeDto> {
    return Promise.resolve({ nodeId, lineage: [], nodes: [] });
  }

  lineageIndex(_docId: string): Promise<LineageMilestoneDto[]> {
    return Promise.resolve([]);
  }

  lineageParagraphMap(_docId: string): Promise<ParagraphMarkDto[]> {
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

  // The taste profile (Phase 3 B2). Nothing is stored in the browser, so the profile read is honestly empty (the panel
  // renders, read-only, with the reason); every write is refused.
  tasteProfile(docId: string): Promise<TasteProfileDto> {
    return Promise.resolve({
      traits: [],
      rules: [],
      settings: { docId, docScope: "global", globalResetAtMs: null, docResetAtMs: null, vaultOnly: false },
      effective: { traits: [], rules: [], negative: [], omitted: 0, omittedIds: [] },
    });
  }

  tasteSetTraitState(_docId: string, _traitId: number, _state: TraitState): Promise<TasteWriteResult> {
    return desktopOnly();
  }

  tasteAddRule(_docId: string, _scope: TasteScope, _text: string, _priority: number): Promise<TasteWriteResult> {
    return desktopOnly();
  }

  tasteRetireRule(_ruleId: number): Promise<TasteWriteResult> {
    return desktopOnly();
  }

  tasteReset(_scope: TasteScope, _docId?: string): Promise<TasteWriteResult> {
    return desktopOnly();
  }

  docSetTasteScope(_docId: string, _scope: DocTasteScope): Promise<TasteWriteResult> {
    return desktopOnly();
  }

  docSetVaultOnly(_docId: string, _vaultOnly: boolean): Promise<TasteWriteResult> {
    return desktopOnly();
  }

  // The margin (Phase 4 A). Nothing is stored in the browser: reads are honestly empty, writes are refused.
  proposalList(_docId: string): Promise<ProposalDto[]> {
    return Promise.resolve([]);
  }

  threadList(_docId: string): Promise<ThreadDto[]> {
    return Promise.resolve([]);
  }

  proposalCreate(_req: ProposalCreateReq): Promise<MarginWriteResult> {
    return desktopOnly();
  }

  proposalRequest(_req: ProposalRequestReq): Promise<ProposalDto> {
    return desktopOnly();
  }

  proposalRecompute(_req: ProposalRecomputeReq): Promise<ProposalDto> {
    return desktopOnly();
  }

  proposalResolve(_req: ProposalResolveReq): Promise<WriteAck> {
    return desktopOnly();
  }

  threadCreate(_docId: string, _nodeId: string, _body: string): Promise<MarginWriteResult> {
    return desktopOnly();
  }

  threadReply(_threadId: string, _body: string, _parents?: readonly string[], _kind?: "reply" | "merge"): Promise<MarginWriteResult> {
    return desktopOnly();
  }

  threadSetStatus(_threadId: string, _status: "open" | "resolved"): Promise<WriteAck> {
    return desktopOnly();
  }

  threadMove(_threadId: string, _nodeId: string): Promise<WriteAck> {
    return desktopOnly();
  }

  // The margin agent (Phase 4 B). The browser has no agent: it reads as Summoned and nothing can change that.
  agentSession(_docId: string): Promise<AgentSessionView> {
    return Promise.resolve(SUMMONED_SESSION());
  }

  agentSetMode(_docId: string, _mode: AgentMode): Promise<AgentSessionView> {
    return desktopOnly();
  }

  agentSetRecipeMuted(_docId: string, _recipe: RecipeName, _muted: boolean): Promise<AgentSessionView> {
    return desktopOnly();
  }

  agentPass(_snapshot: AgentSnapshot): Promise<AgentPassResult> {
    return desktopOnly();
  }

  agentWholeWork(_snapshot: AgentSnapshot, _profile: Exclude<AgentMode, "summoned">): Promise<AgentSweepResult> {
    return desktopOnly();
  }

  agentCancel(_docId: string): Promise<boolean> {
    return Promise.resolve(false);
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
  | "tasteProfile"
  | "tasteSetTraitState"
  | "tasteAddRule"
  | "tasteRetireRule"
  | "tasteReset"
  | "docSetTasteScope"
  | "docSetVaultOnly"
>;

/** The margin's methods (Phase 4 A), for tests that build a storage fake by hand. */
export type MarginMethods = Pick<
  Storage,
  | "proposalList"
  | "threadList"
  | "proposalCreate"
  | "proposalRequest"
  | "proposalRecompute"
  | "proposalResolve"
  | "threadCreate"
  | "threadReply"
  | "threadSetStatus"
  | "threadMove"
  | "agentSession"
  | "agentSetMode"
  | "agentSetRecipeMuted"
  | "agentPass"
  | "agentWholeWork"
  | "agentCancel"
>;

export function marginMethodsOf(s: Storage): MarginMethods {
  return {
    proposalList: (docId) => s.proposalList(docId),
    threadList: (docId) => s.threadList(docId),
    proposalCreate: (req) => s.proposalCreate(req),
    proposalRequest: (req) => s.proposalRequest(req),
    proposalRecompute: (req) => s.proposalRecompute(req),
    proposalResolve: (req) => s.proposalResolve(req),
    threadCreate: (docId, nodeId, body) => s.threadCreate(docId, nodeId, body),
    threadReply: (threadId, body, parents, kind) => s.threadReply(threadId, body, parents, kind),
    threadSetStatus: (threadId, status) => s.threadSetStatus(threadId, status),
    threadMove: (threadId, nodeId) => s.threadMove(threadId, nodeId),
    agentSession: (docId) => s.agentSession(docId),
    agentSetMode: (docId, mode) => s.agentSetMode(docId, mode),
    agentSetRecipeMuted: (docId, recipe, muted) => s.agentSetRecipeMuted(docId, recipe, muted),
    agentPass: (snapshot) => s.agentPass(snapshot),
    agentWholeWork: (snapshot, profile) => s.agentWholeWork(snapshot, profile),
    agentCancel: (docId) => s.agentCancel(docId),
  };
}

/** Ghost View's three reads, for tests that build a storage fake by hand. */
export type LineageMethods = Pick<Storage, "lineageForNode" | "lineageIndex" | "lineageParagraphMap">;

export function lineageMethodsOf(s: Storage): LineageMethods {
  return {
    lineageForNode: (docId, nodeId) => s.lineageForNode(docId, nodeId),
    lineageIndex: (docId) => s.lineageIndex(docId),
    lineageParagraphMap: (docId) => s.lineageParagraphMap(docId),
  };
}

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
    tasteProfile: (docId) => s.tasteProfile(docId),
    tasteSetTraitState: (docId, traitId, state) => s.tasteSetTraitState(docId, traitId, state),
    tasteAddRule: (docId, scope, text, priority) => s.tasteAddRule(docId, scope, text, priority),
    tasteRetireRule: (ruleId) => s.tasteRetireRule(ruleId),
    tasteReset: (scope, docId) => s.tasteReset(scope, docId),
    docSetTasteScope: (docId, scope) => s.docSetTasteScope(docId, scope),
    docSetVaultOnly: (docId, vaultOnly) => s.docSetVaultOnly(docId, vaultOnly),
  };
}
