// The portable WASM init helper: single-flight/idempotent in node, and the only caller of initializeWasm.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { isWasmInitialized } from "@automerge/automerge/slim";
import { describe, expect, it } from "vitest";
import { ensureReady } from "../src/automerge/init";

describe("ensureReady", () => {
  it("boots the slim WASM in node, idempotently and single-flight", async () => {
    const p1 = ensureReady();
    const p2 = ensureReady();
    await Promise.all([p1, p2]);
    expect(isWasmInitialized()).toBe(true);
    await ensureReady(); // second call after init is a no-op, not a second initializeWasm
    expect(isWasmInitialized()).toBe(true);
  });

  it("only init.ts calls initializeWasm, and nothing imports the fat (non-slim) entry", () => {
    const root = new URL("../src/", import.meta.url);
    const offenders: string[] = [];
    const walk = (dir: URL) => {
      for (const name of readdirSync(dir)) {
        const isDir = statSync(new URL(name, dir)).isDirectory();
        const u = new URL(name + (isDir ? "/" : ""), dir);
        if (isDir) walk(u);
        else if (/\.(ts|tsx)$/.test(name) && !/\.test\.ts$/.test(name)) {
          const src = readFileSync(u, "utf8");
          if (/initializeWasm\s*\(/.test(src) && !u.pathname.endsWith("/automerge/init.ts")) offenders.push(`${u.pathname}: initializeWasm`);
          if (/from\s+["']@automerge\/automerge["']/.test(src)) offenders.push(`${u.pathname}: imports the non-slim entry`);
        }
      }
    };
    walk(root);
    expect(offenders).toEqual([]);
  });
});
