import { statusLabel, type StorageState } from "./status";

const storage: StorageState = { kind: "memory" };

export function App() {
  return (
    <main>
      <header>
        <h1>Stet</h1>
        <span role="status" data-testid="status-badge">
          {statusLabel(storage)}
        </span>
      </header>
      {/* S4: CodeMirror editor mounts here. */}
    </main>
  );
}
