import { useCallback, useState } from "react";
import { EditorPane } from "./EditorPane";
import { INITIAL_STORAGE_STATE, reduceStorage, statusLabel } from "./status";
import type { StorageEvent, StorageState } from "./status";

/**
 * The shell. It owns exactly one piece of state: the storage badge, and the only thing that changes it is a
 * `StorageEvent` (an ack or a failure from a write) run through `reduceStorage`. The editor never sets it.
 */
export function App() {
  const [storage, setStorage] = useState<StorageState>(INITIAL_STORAGE_STATE);
  const onStorageEvent = useCallback((e: StorageEvent) => setStorage((s) => reduceStorage(s, e)), []);

  return (
    <main>
      <header>
        <h1>Stet</h1>
        <span role="status" data-testid="status-badge">
          {statusLabel(storage)}
        </span>
      </header>
      <EditorPane onStorageEvent={onStorageEvent} />
    </main>
  );
}
