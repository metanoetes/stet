import { useCallback, useState } from "react";
import type { Storage } from "../storage";
import { EditorPane } from "./EditorPane";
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
 */
export function App({ storage }: AppProps) {
  const [storageState, setStorageState] = useState<StorageState>(INITIAL_STORAGE_STATE);
  const [replay, setReplay] = useState<ReplayStatus | null>(null);
  const onStorageEvent = useCallback((e: StorageEvent) => setStorageState((s) => reduceStorage(s, e)), []);

  return (
    <main>
      <header>
        <h1>Stet</h1>
        <span role="status" data-testid="status-badge">
          {statusLabel(storageState, replay)}
        </span>
      </header>
      <EditorPane
        onStorageEvent={onStorageEvent}
        onReplayChange={setReplay}
        {...(storage ? { storage } : {})}
      />
    </main>
  );
}
