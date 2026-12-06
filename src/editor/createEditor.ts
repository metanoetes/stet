// The CM6 shell: markdown, prose theme, paragraph field, node gutter, and the S3 binding with S4's onChange.
import { defaultKeymap, insertNewline } from "@codemirror/commands";
import { markdown } from "@codemirror/lang-markdown";
import { EditorState } from "@codemirror/state";
import { EditorView, keymap } from "@codemirror/view";
import { attach } from "../automerge/cmBinding";
import type { CmPort, DocRef } from "../automerge/cmBinding";
import { paragraphEnter } from "./enter";
import { nodeGutter } from "./gutter";
import { paraExtensions } from "./paraField";
import type { ParaConfig } from "./paraField";
import { createSession } from "./session";
import type { LocalChange, Session } from "./session";
import { prose } from "./theme";

export interface EditorOptions {
  parent: HTMLElement;
  /** The box that owns the Automerge doc (S3: docs are immutable values, so `attach` takes a box). */
  doc: DocRef;
  /** The S3 binding's `attach`. Injectable so a test can wrap it; defaults to the vendored one. */
  binding?: typeof attach;
  /** Id minting and the clock. Defaults: CSPRNG ids, Date.now. Tests inject seeded ones. */
  config?: Partial<ParaConfig>;
  /** S5: observes every local change (edits and reconcile changes) in the turn it was made. */
  onLocalChange?: (c: LocalChange) => void;
}

export interface EditorHandle {
  view: EditorView;
  session: Session;
  dispose(): void;
}

export function createEditor({ parent, doc, binding = attach, config, onLocalChange }: EditorOptions): EditorHandle {
  const state = EditorState.create({
    doc: "",
    extensions: [
      paraExtensions(config),
      markdown(),
      prose,
      nodeGutter(),
      EditorView.lineWrapping,
      keymap.of([
        { key: "Enter", run: paragraphEnter },
        { key: "Shift-Enter", run: insertNewline },
        ...defaultKeymap,
      ]),
    ],
  });
  const view = new EditorView({ state, parent });
  const port: CmPort = { get state() { return view.state; }, dispatch: (spec) => view.dispatch(spec) };
  const session = createSession({ ref: doc, port, bind: (opts) => binding(doc, view, opts), ...(onLocalChange ? { onLocalChange } : {}) });

  return {
    view,
    session,
    dispose() {
      session.detach();
      view.destroy();
    },
  };
}
