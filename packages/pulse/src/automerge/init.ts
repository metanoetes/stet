// The ONLY caller of initializeWasm (asserted by the pulse source scan in automerge-init.test.ts).
//
// No Vite wasm plugin, no top-level await (PROPOSAL §4.2). Two sources, one API:
//   - browser / Tauri webview: the package's `./automerge.wasm` export as a Vite `?url` asset;
//   - Vitest/node: that import is a root-relative path, not fetchable, so read the bytes from disk.
import { initializeWasm, isWasmInitialized } from "@automerge/automerge/slim";

/**
 * Where the node path looks, relative to this file:
 * <repo>/node_modules/@automerge/automerge/dist/automerge.wasm
 * (packages/pulse/src/automerge -> four levels up to the repo root).
 */
const NODE_WASM = "../../../../node_modules/@automerge/automerge/dist/automerge.wasm";

let inflight: Promise<void> | null = null;

function isNode(): boolean {
  const p = (globalThis as { process?: { versions?: { node?: string } } }).process;
  // Not gated on `window`: Vitest's jsdom environment has both `window` and Node's `process`, and needs the file path.
  // A real webview (Tauri/WKWebView) has no `process.versions.node`.
  return typeof p?.versions?.node === "string";
}

async function load(): Promise<{ source: string; blob: Uint8Array | string }> {
  if (isNode()) {
    const url = new URL(NODE_WASM, import.meta.url);
    const { readFile } = await import(/* @vite-ignore */ "node:fs/promises");
    return { source: `file ${url.pathname}`, blob: new Uint8Array(await readFile(url)) };
  }
  const { default: wasmUrl } = await import("@automerge/automerge/automerge.wasm?url");
  return { source: `url ${wasmUrl}`, blob: wasmUrl };
}

/** Idempotent and single-flight. A failure names the attempted source and may be retried. */
export function ensureReady(): Promise<void> {
  if (isWasmInitialized()) return Promise.resolve();
  inflight ??= (async () => {
    let source = "(unresolved)";
    try {
      const l = await load();
      source = l.source;
      await initializeWasm(l.blob);
    } catch (e) {
      throw new Error(`Automerge WASM failed to initialise from ${source}: ${(e as Error).message}`, { cause: e });
    }
  })().catch((e: unknown) => {
    inflight = null; // allow a retry after a failure
    throw e;
  });
  return inflight;
}
