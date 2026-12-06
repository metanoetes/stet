import { useCallback, useState } from "react";
import type { Storage } from "../storage";
import { selectStorage } from "../storage";
import { EditorPane } from "./EditorPane";
import { Settings } from "./Settings";
import { INITIAL_STORAGE_STATE, reduceStorage, statusLabel } from "./status";
import type { ReplayStatus, StorageEvent, StorageState } from "./status";

export interface AppProps {
  /** Optional storage override for tests; production omits it. */
  storage?: Storage;
}

/**
 * The shell. Storage durability state moves ONLY via `StorageEvent` through `reduceStorage`.
 * While scrubbing historical states (`replay !== null`), `statusLabel` shows an explicit read-only replay label
 * without mutating `storage` or faking a frontier save.
 *
 * Settings (Phase 3) is a panel behind a gear in the header. It is never opened on its own: first launch stays
 * silent (guardrail G1), and nothing in the app needs Settings to write.
 */
export function App({ storage }: AppProps) {
  const [storageState, setStorageState] = useState<StorageState>(INITIAL_STORAGE_STATE);
  const [replay, setReplay] = useState<ReplayStatus | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const onStorageEvent = useCallback((e: StorageEvent) => setStorageState((s) => reduceStorage(s, e)), []);
  // `selectStorage()` answers the same adapter object every time, so this is stable across renders.
  const settingsStorage = storage ?? selectStorage();

  return (
    <main>
      <header>
        <h1>Stet</h1>
        <span role="status" data-testid="status-badge">
          {statusLabel(storageState, replay)}
        </span>
        <button
          type="button"
          className="gear"
          data-testid="open-settings"
          aria-label="Settings"
          aria-pressed={settingsOpen}
          onClick={() => setSettingsOpen((open) => !open)}
        >
          ⚙ Settings
        </button>
      </header>
      <div className="app-body">
        <EditorPane
          onStorageEvent={onStorageEvent}
          onReplayChange={setReplay}
          {...(storage ? { storage } : {})}
        />
        {settingsOpen ? <Settings storage={settingsStorage} onClose={() => setSettingsOpen(false)} /> : null}
      </div>
    </main>
  );
}
