import { useEffect, useRef, useState } from "react";
import { ensureReady } from "../automerge/init";
import type { DocRef } from "../automerge/cmBinding";
import { initDoc } from "../core/schema/doc";
import { createEditor } from "../editor/createEditor";

/** 16 random bytes as 32 lowercase hex: the `docs.doc_id` shape. S5 replaces this with the id minted in Rust. */
function newDocId(): string {
  return Array.from(globalThis.crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, "0")).join("");
}

/**
 * Mounts the editor. S4 only: the document lives in memory and has NO `author` yet; S5 supplies the human pubkey
 * from the identity service and loads the real doc, so until then this is a scratch pad, not a journal.
 */
export function EditorPane() {
  const host = useRef<HTMLDivElement>(null);
  const doc = useRef<DocRef | null>(null);
  const [state, setState] = useState<"booting" | "ready" | "failed">("booting");

  useEffect(() => {
    ensureReady().then(
      () => setState("ready"),
      () => setState("failed"),
    );
  }, []);

  useEffect(() => {
    if (state !== "ready" || !host.current) return;
    // One DocRef for the life of the page: StrictMode mounts, unmounts and mounts again, and the second editor must see the same doc.
    doc.current ??= { doc: initDoc(newDocId()) };
    const editor = createEditor({ parent: host.current, doc: doc.current });
    return () => editor.dispose();
  }, [state]);

  return (
    <div className="editor-pane" ref={host} data-testid="editor">
      {state === "failed" ? <p role="alert">The editor engine failed to start.</p> : null}
    </div>
  );
}
