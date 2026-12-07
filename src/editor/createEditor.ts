// The CM6 shell: markdown, prose theme, paragraph field, node gutter, S3 binding with S4's onChange, and Phase 2 read-only replay.
import * as A from "@automerge/automerge/slim";
import { defaultKeymap, insertNewline } from "@codemirror/commands";
import { markdown } from "@codemirror/lang-markdown";
import { Annotation, Compartment, EditorState } from "@codemirror/state";
import { EditorView, keymap } from "@codemirror/view";
import { attach, fromAutomerge } from "../automerge/cmBinding";
import type { CmPort, DocRef } from "../automerge/cmBinding";
import { paraEntriesOf } from "../core/events/derive";
import type { StetDoc } from "../core/schema/doc";
import { paragraphEnter } from "./enter";
import { ghostOpener, nodeGutter, setLineageMarks } from "./gutter";
import type { LineageMarks } from "./gutter";
import { paraExtensions, setParas } from "./paraField";
import type { ParaConfig } from "./paraField";
import { createSession } from "./session";
import type { LocalChange, Session } from "./session";
import { prose } from "./theme";

/** Private annotation allowing only `enterReplay` and `exitReplay` to swap the view's displayed text during replay. */
const allowReplaySwap = Annotation.define<boolean>();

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
  /** Phase 3 C: a gutter dot was activated. Opens Ghost View; the editor itself writes nothing on this path. */
  onOpenGhost?: (nodeId: string) => void;
}

export interface EditorHandle {
  view: EditorView;
  session: Session;
  /**
   * Display `replayDoc` in strict read-only replay mode.
   * Never mutates `doc.doc`, never advances or creates Automerge changes, and never invokes `onLocalChange`.
   */
  enterReplay(replayDoc: A.Doc<StetDoc>): void;
  /** Restore the frontier document (`doc.doc`) and re-enable editing, emitting zero Automerge changes or storage writes. */
  exitReplay(): void;
  /** True while the editor is displaying a historical replay snapshot. */
  isReplaying(): boolean;
  /** Mark the paragraphs that have lineage (an effect-only transaction: no document change, no Automerge change). */
  setLineageMarks(marks: LineageMarks): void;
  dispose(): void;
}

export function createEditor({ parent, doc, binding = attach, config, onLocalChange, onOpenGhost }: EditorOptions): EditorHandle {
  const replayCompartment = new Compartment();
  const replayGuard = [
    EditorState.readOnly.of(true),
    EditorView.editable.of(false),
    EditorState.transactionFilter.of((tr) => (!tr.docChanged || tr.annotation(allowReplaySwap) ? tr : [])),
  ];

  const state = EditorState.create({
    doc: "",
    extensions: [
      replayCompartment.of([]),
      paraExtensions(config),
      markdown(),
      prose,
      nodeGutter(),
      ...(onOpenGhost ? [ghostOpener.of(onOpenGhost)] : []),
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
  let replaying = false;

  return {
    view,
    session,
    enterReplay(replayDoc: A.Doc<StetDoc>) {
      replaying = true;
      const body = typeof replayDoc.body === "string" ? replayDoc.body : "";
      const paras = paraEntriesOf(replayDoc);
      const cur = view.state.doc.toString();
      view.dispatch({
        ...(cur !== body ? { changes: { from: 0, to: cur.length, insert: body } } : {}),
        effects: [replayCompartment.reconfigure(replayGuard), setParas.of(paras)],
        annotations: [fromAutomerge.of(true), allowReplaySwap.of(true)],
      });
    },
    exitReplay() {
      if (!replaying) return;
      replaying = false;
      const frontier = doc.doc;
      const body = typeof frontier.body === "string" ? frontier.body : "";
      const paras = paraEntriesOf(frontier);
      const cur = view.state.doc.toString();
      view.dispatch({
        ...(cur !== body ? { changes: { from: 0, to: cur.length, insert: body } } : {}),
        effects: [replayCompartment.reconfigure([]), setParas.of(paras)],
        annotations: [fromAutomerge.of(true), allowReplaySwap.of(true)],
      });
    },
    isReplaying: () => replaying,
    setLineageMarks(marks: LineageMarks) {
      view.dispatch({ effects: setLineageMarks.of(marks) });
    },
    dispose() {
      session.detach();
      view.destroy();
    },
  };
}
