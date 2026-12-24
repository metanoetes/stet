// The small public CM6 <-> Automerge boundary for @stet/trace.
//
// What a caller does:
//
//   import { ensureReady, initDoc, createStetEditor } from "./codemirror";
//   await ensureReady();                                  // WASM, once (idempotent)
//   const ref = { doc: initDoc(docId) };                  // or { doc: loadDoc(bytes) }
//   const editor = createStetEditor(ref, { parent });     // real EditorView + anchor persistence
//   editor.anchorPointAt(pos) / editor.selectionAnchors() // live node id + UTF-16 offset
//   ref.doc = merge(ref.doc, peer); editor.pull();        // remote changes into CM
//   editor.detach();                                      // CM edits stop reaching Automerge
//
// The durable anchor planner lives in ./anchors; the vendored sync in ./automerge/cmBinding. This file
// only wires them to a live EditorView and exposes the read helpers a pulse adapter needs.

import type * as A from "@automerge/automerge/slim";
import { EditorState, StateEffect } from "@codemirror/state";
import type { Extension } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { attach } from "./automerge/cmBinding";
import type { CmPort, DocRef } from "./automerge/cmBinding";
import type { StetDoc } from "./automerge/doc";
import { createSession } from "./anchors/session";
import type { LocalChange, Session } from "./anchors/session";
import { paraExtensions, paraField } from "./anchors/paraField";
import type { ParaConfig } from "./anchors/paraField";
import type { ParaEntry } from "./anchors/plan";
import type { AnchorPoint, SelectionRange } from "./types";

/** The paragraph field extension. Use it when you build the EditorState yourself (e.g. to add `history()`). */
export function stetExtensions(config?: Partial<ParaConfig>): Extension {
  return paraExtensions(config);
}

/** A CM position as a live node anchor: node_id + UTF-16 offset into that node's text, or null in a gap. */
export function anchorPointAt(paras: readonly ParaEntry[], pos: number): AnchorPoint | null {
  for (const p of paras) {
    if (pos >= p.start && pos <= p.end) return { node_id: p.id, offset: pos - p.start };
  }
  return null;
}

/** The subset of a CM selection we need (EditorSelection and its main range both match). */
export interface SelectionLike {
  readonly anchor: number;
  readonly head: number;
}

/**
 * A CM selection as TRACE_SCHEMA's `SelectionRange`. Null unless BOTH endpoints sit in a live paragraph:
 * a cursor in a blank-line gap has no node id (TRACE_SCHEMA: nodes that are not live have no fabricated id).
 */
export function selectionRangeFor(paras: readonly ParaEntry[], sel: SelectionLike): SelectionRange | null {
  const anchor = anchorPointAt(paras, sel.anchor);
  const head = anchorPointAt(paras, sel.head);
  if (!anchor || !head) return null;
  return { anchor, head, collapsed: sel.anchor === sel.head };
}

export interface StetWireOptions {
  /** Id minting and clock for anchor planning. Defaults: CSPRNG ids, Date.now. Tests inject seeded ones. */
  config?: Partial<ParaConfig>;
  /** Observes every local change (typing and reconcile anchor-only changes) in the turn it was made. */
  onLocalChange?: (c: LocalChange) => void;
}

export interface CreateStetEditorOptions extends StetWireOptions {
  /** Parent element for the EditorView this call creates. */
  parent?: HTMLElement;
  /** Extra extensions for the created state (e.g. `history()` from @codemirror/commands). */
  extensions?: Extension;
}

export interface AttachStetEditorOptions extends StetWireOptions {}

export interface StetEditor {
  readonly view: EditorView;
  readonly ref: DocRef;
  readonly session: Session;
  /** The current Automerge document (the same value as `ref.doc`). */
  readonly doc: A.Doc<StetDoc>;
  /** The live CM <-> node id map, in document order (start/end offsets are CM positions). */
  paragraphs(): readonly ParaEntry[];
  /** Live node id + offset for a CM position, or null when it falls in a blank-line gap. */
  anchorPointAt(pos: number): AnchorPoint | null;
  /** TRACE_SCHEMA SelectionRange for a CM selection (defaults to the view's main selection), or null. */
  selectionAnchors(selection?: SelectionLike): SelectionRange | null;
  /** Apply Automerge changes merged into ref.doc to CM, then settle the anchor map. */
  pull(): boolean;
  /** Stop syncing. Later CM edits no longer reach Automerge and `pull()` is a no-op. */
  detach(): void;
  /** Detach and destroy the EditorView. */
  dispose(): void;
}

/** Wrap an existing EditorView: add the paragraph field if absent, load the body, settle its anchors. */
export function attachStetEditor(ref: DocRef, view: EditorView, opts: AttachStetEditorOptions = {}): StetEditor {
  if (!view.state.field(paraField, false)) {
    view.dispatch({ effects: StateEffect.appendConfig.of(paraExtensions(opts.config)) });
  }
  const port: CmPort = {
    get state() {
      return view.state;
    },
    dispatch: (spec) => {
      view.dispatch(spec);
    },
  };
  const session = createSession({
    ref,
    port,
    bind: (wireOpts) => attach(ref, view, wireOpts),
    ...(opts.onLocalChange ? { onLocalChange: opts.onLocalChange } : {}),
  });
  let detached = false;
  const handle: StetEditor = {
    view,
    ref,
    session,
    get doc() {
      return ref.doc;
    },
    paragraphs: () => session.paragraphs(),
    anchorPointAt: (pos) => anchorPointAt(session.paragraphs(), pos),
    selectionAnchors: (selection) => selectionRangeFor(session.paragraphs(), selection ?? view.state.selection.main),
    pull: () => (detached ? false : session.pull()),
    detach() {
      if (detached) return;
      detached = true;
      session.detach();
    },
    dispose() {
      handle.detach();
      view.destroy();
    },
  };
  return handle;
}

/** Create an EditorView (empty state + paragraph field) and bind it to `ref.doc`. */
export function createStetEditor(ref: DocRef, opts: CreateStetEditorOptions = {}): StetEditor {
  const extensions: Extension[] = [stetExtensions(opts.config)];
  if (opts.extensions) extensions.push(opts.extensions);
  const state = EditorState.create({ extensions });
  const view = opts.parent ? new EditorView({ state, parent: opts.parent }) : new EditorView({ state });
  return attachStetEditor(ref, view, opts);
}

/** WASM boot, idempotent; call once before any Automerge operation. */
export { ensureReady } from "./automerge/init";

export {
  BODY,
  SCHEMA_VERSION,
  getDocHeads,
  initDoc,
  loadDoc,
  mintNodeId,
  plainAnchors,
  readDeletedAnchorPassages,
  readDocHistoryFrames,
  readWitnesses,
  saveDoc,
} from "./automerge/doc";
export type { Anchor, DeletedAnchorPassage, DocHistoryFrame, NodeId } from "./automerge/doc";
export type { StetDoc } from "./automerge/doc";
export { attach, fromAutomerge, Sync } from "./automerge/cmBinding";
export type { Attachment, CmPort, SyncOptions } from "./automerge/cmBinding";
export type { DocRef } from "./automerge/cmBinding";
export { createSession } from "./anchors/session";
export { paraConfig, paraField, setParas } from "./anchors/paraField";
export type { ParaConfig, ParaState } from "./anchors/paraField";
export { resolveAnchors, splitParagraphs, writeOps } from "./anchors/index";
export type { AnchorOp, ParaEntry } from "./anchors/index";
export type { LocalChange, Session } from "./anchors/session";
export type { AnchorPoint, SelectionRange } from "./types";
