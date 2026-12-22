import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

// No vite-plugin-wasm, no top-level await.
// Automerge's WASM arrives via an explicit asset URL, not a plugin: see src/automerge/init.ts
// (`@automerge/automerge/automerge.wasm?url` in the browser, bytes from disk under Vitest/node).
export default defineConfig({
  plugins: [react()],
  server: { port: 5174, strictPort: true, open: false },
  build: { target: "es2022" },
  test: {
    environment: "node",
    include: [
      "src/**/*.test.ts",
      "packages/pulse/**/*.test.ts",
      "packages/dsh-plugin-stet/src/**/*.test.mjs",
    ],
  },
});
