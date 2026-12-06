import { useEffect, useRef, useState } from "react";
import * as A from "@automerge/automerge/slim";
import { ensureReady } from "../automerge/init";
import type { DocRef } from "../automerge/cmBinding";
import { initDoc } from "../core/schema/doc";
import type { StetDoc } from "../core/schema/doc";
import { createEditor } from "../editor/createEditor";
import type { EditorHandle } from "../editor/createEditor";
import { persistChange } from "../editor/persist";
import type { LocalChange } from "../editor/session";
import { selectStorage } from "../storage";
import type { StorageEvent } from "./status";

/** 16 random bytes as 32 lowercase hex: the `docs.doc_id` shape. Only the browser (no vault) mints its own. */
function newDocId(): string {
  return Array.from(globalThis.crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, "0")).join("");
}

/**
 * Mounts the editor over the vault's document (desktop) or an in-memory scratch pad (browser).
 *
 * Boot order, all of it before the first keystroke can land:
 *   1. Automerge WASM; 2. the storage adapter's `ready()` (a vault that cannot open is reported, not hidden);
 *   3. the identity (human pubkey) and the stored changes; 4. the document, replayed from the changes, authored
 *   by the human key; 5. the editor, with `persistChange` as its `onLocalChange`. A fresh document's genesis
 *   change is persisted before the editor exists, so every change the document ever had is in `am_changes`.
 *
 * In the browser there is no identity: the document has no `author` and nothing is written anywhere (S4's rule).
 */
export function EditorPane({ onStorageEvent }: { onStorageEvent: (e: StorageEvent) => void }) {
  const host = useRef<HTMLDivElement>(null);
  const doc = useRef<DocRef | null>(null);
  const editor = useRef<EditorHandle | null>(null);
  const [state, setState] = useState<"booting" | "ready" | "failed">("booting");

  useEffect(() => {
    let cancelled = false;
    setState("booting");
    (async () => {
      await ensureReady();
      if (cancelled) return;
      const storage = selectStorage();
      const ok = await storage.ready();
      if (cancelled) return;
      if (!ok) {
        onStorageEvent({ type: "error", code: storage.openFailure() ?? "quarantined", message: "the storage vault did not open" });
      }
      const identity = ok ? await storage.identity() : null;
      if (cancelled) return;

      let d: A.Doc<StetDoc>;
      let genesis: LocalChange | null = null;
      if (identity) {
        const opts = { author: identity.humanPubkey };
        const loaded = await storage.loadDoc(identity.defaultDocId);
        if (cancelled) return;
        const base = loaded.snapshot ? A.load<StetDoc>(loaded.snapshot, opts) : A.init<StetDoc>(opts);
        if (loaded.snapshot !== null || loaded.changes.length > 0) {
          d = loaded.changes.length > 0 ? A.applyChanges(base, loaded.changes)[0] : base;
        } else {
          const before = base;
          d = initDoc(identity.defaultDocId, opts);
          genesis = { before, after: d, patches: [], tr: null };
        }
      } else {
        d = initDoc(newDocId());
      }

      // One DocRef for the life of the page: StrictMode mounts, unmounts and mounts again, and the second editor must see the same doc.
      doc.current ??= { doc: d };
      const onLocalChange = identity
        ? (c: LocalChange) => persistChange(c, { storage, actorPubkey: identity.humanPubkey, now: Date.now, onEvent: onStorageEvent })
        : undefined;
      if (genesis && onLocalChange && doc.current.doc === d) onLocalChange(genesis);
      if (!host.current) return;
      editor.current = createEditor({ parent: host.current, doc: doc.current, ...(onLocalChange ? { onLocalChange } : {}) });
      setState("ready");
    })().catch((e: unknown) => {
      console.error(e);
      setState("failed");
    });
    return () => {
      cancelled = true;
      editor.current?.dispose();
      editor.current = null;
    };
  }, [onStorageEvent]);

  return (
    <div className="editor-pane" ref={host} data-testid="editor">
      {state === "failed" ? <p role="alert">The editor engine failed to start.</p> : null}
    </div>
  );
}
