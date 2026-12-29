import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

const traceFile = (rel: string) =>
  decodeURIComponent(new URL(`./packages/trace/src/${rel}`, import.meta.url).pathname);

const uiSharedFile = (rel: string) =>
  decodeURIComponent(new URL(`./packages/ui-shared/src/${rel}`, import.meta.url).pathname);

// No vite-plugin-wasm, no top-level await.
export default defineConfig({
  plugins: [react()],
  resolve: {
    alias: [
      { find: /^@stet\/trace$/, replacement: traceFile("index.ts") },
      { find: /^@stet\/trace\/codemirror$/, replacement: traceFile("codemirror.ts") },
      { find: /^@stet\/trace\/codemirror-trace$/, replacement: traceFile("codemirror-trace.ts") },
      { find: /^@stet\/trace\/stet-codemirror-trace$/, replacement: traceFile("stet-codemirror-trace.ts") },
      { find: /^@stet\/trace\/trace$/, replacement: traceFile("trace.ts") },
      { find: /^@stet\/trace\/types$/, replacement: traceFile("types.ts") },
      { find: /^@stet\/ui-shared\/(.+)$/, replacement: uiSharedFile("$1.js") },
    ],
  },
  build: { target: "es2022" },
  test: {
    environment: "node",
    include: [
      "packages/trace/**/*.test.ts",
      "packages/ui-shared/src/**/*.test.mjs",
      "plugins/*/src/**/*.test.mjs",
    ],
  },
});
