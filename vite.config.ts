/// <reference types="vitest/config" />
import { defineConfig } from "vite";

export default defineConfig({
  server: { port: 5174, strictPort: true, open: false },
  build: { target: "es2020" },
  test: { include: ["src/**/*.test.ts"] },
});
