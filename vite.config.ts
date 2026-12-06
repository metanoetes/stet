import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

// No vite-plugin-wasm, no top-level await.
// TODO(S3): Automerge's WASM arrives via an explicit asset URL, not a plugin:
//   import wasmUrl from "@automerge/automerge/automerge.wasm?url";
//   await initializeWasm(wasmUrl)   // from "@automerge/automerge/slim"
export default defineConfig({
  plugins: [react()],
  server: { port: 5174, strictPort: true, open: false },
  build: { target: "es2022" },
  test: { environment: "node", include: ["src/**/*.test.ts"] },
});
