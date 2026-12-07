import { useCallback, useEffect, useRef, useState } from "react";
import * as A from "@automerge/automerge/slim";
import { ensureReady } from "../automerge/init";
import type { DocRef } from "../automerge/cmBinding";
import { appendReplayStep, buildReplayLog, emptyReplayLog, replayDocAtTx } from "../core/events/replay";
import type { L1TimelinePoint, ReplayLog } from "../core/events/replay";
import { paraEntriesOf } from "../core/events/derive";
import type { L1Row } from "../core/events/derive";
import type { LineageMilestoneDto } from "../core/lineage/ghost";
import { initDoc } from "../core/schema/doc";
import type { StetDoc } from "../core/schema/doc";
import { createEditor } from "../editor/createEditor";
import type { EditorHandle } from "../editor/createEditor";
import { marksFromDto } from "../editor/gutter";
import type { LineageMarks } from "../editor/gutter";
import { deriveEvents, persistChange } from "../editor/persist";
import type { LocalChange } from "../editor/session";
import { selectStorage } from "../storage";
import type { BurstDto, Storage } from "../storage";
import { GhostView } from "./GhostView";
import { Scrubber } from "./Scrubber";
import type { ScrubberZoom } from "./Scrubber";
import type { ReplayStatus, StorageEvent } from "./status";

const BROWSER_REPLAY_ACTOR = "0".repeat(64);

/** Layer 3 rows arrive from a background worker, out of band, so the desktop pane looks again now and then. */
const LINEAGE_POLL_MS = 10_000;

/** Which paragraph Ghost View is open on, and (when it was opened from a milestone) which entry to show first. */
interface GhostTarget {
  nodeId: string;
  focusLineageId: string | null;
}

/** 16 random bytes as 32 lowercase hex: the `docs.doc_id` shape. Only the browser (no vault) mints its own. */
function newDocId(): string {
  return Array.from(globalThis.crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, "0")).join("");
}

export interface EditorPaneProps {
  onStorageEvent: (e: StorageEvent) => void;
  onReplayChange?: (replay: ReplayStatus | null) => void;
  /** Optional storage override for headless/component tests; production defaults to `selectStorage()`. */
  storage?: Storage;
}

/**
 * Mounts the editor over the vault's document (desktop) or an in-memory scratch pad (browser), plus the bottom
 * Layer 1 / Layer 2 / Layer 3 replay scrubber and the read-only Ghost View beside the editor.
 *
 * Ghost View (Phase 3 C) is a reader: it opens from a gutter dot or a timeline milestone, calls only the lineage reads,
 * and appends nothing. A milestone click does two read-only things: replay the editor to the milestone's `tx_first`
 * (the existing replay path) and open Ghost View on its paragraph.
 *
 * Boot order, all of it before the first keystroke can land:
 *   1. Automerge WASM; 2. the storage adapter's `ready()` (a vault that cannot open is reported, not hidden);
 *   3. the identity (human pubkey) and the stored changes; 4. the document, replayed from the changes, authored
 *   by the human key; 5. the editor, with `persistChange` as its `onLocalChange`. A fresh document's genesis
 *   change is persisted before the editor exists, so every change the document ever had is in `am_changes`.
 *
 * In the browser there is no identity: the document has no `author` and nothing is written anywhere (S4's rule).
 * During replay, the editor is strictly read-only and never appends changes or events.
 */
export function EditorPane({ onStorageEvent, onReplayChange, storage: injectedStorage }: EditorPaneProps) {
  const host = useRef<HTMLDivElement>(null);
  const doc = useRef<DocRef | null>(null);
  const editor = useRef<EditorHandle | null>(null);
  const replayLog = useRef<ReplayLog>(emptyReplayLog());
  const storageRef = useRef<Storage | null>(null);
  const docIdRef = useRef<string | null>(null);
  const hasVaultRef = useRef<boolean>(false);

  const [state, setState] = useState<"booting" | "ready" | "failed">("booting");
  const [zoom, setZoom] = useState<ScrubberZoom>("l1");
  const [points, setPoints] = useState<readonly L1TimelinePoint[]>([]);
  const [bursts, setBursts] = useState<readonly BurstDto[]>([]);
  const [replayTxId, setReplayTxId] = useState<number | null>(null);
  const [milestones, setMilestones] = useState<readonly LineageMilestoneDto[]>([]);
  const [ghost, setGhost] = useState<GhostTarget | null>(null);
  const lineageMarks = useRef<LineageMarks | null>(null);

  /** Re-read the timeline's milestones and the gutter's marks (two reads, no writes). Desktop vault only. */
  const refreshLineage = useCallback(async () => {
    const s = storageRef.current;
    const docId = docIdRef.current;
    if (!s || !docId || !hasVaultRef.current) return;
    try {
      const [index, map] = await Promise.all([s.lineageIndex(docId), s.lineageParagraphMap(docId)]);
      setMilestones((prev) => (sameMilestones(prev, index) ? prev : index));
      const marks = marksFromDto(map);
      lineageMarks.current = marks;
      editor.current?.setLineageMarks(marks);
    } catch {
      // A lineage read error never touches the write log; the gutter and timeline simply keep what they had.
    }
  }, []);

  const openGhostFromGutter = useCallback((nodeId: string) => setGhost({ nodeId, focusLineageId: null }), []);

  const refreshBursts = useCallback(async () => {
    const s = storageRef.current;
    const docId = docIdRef.current;
    if (!s || !docId || !hasVaultRef.current) return;
    try {
      const next = await s.l2Bursts(docId, null, null);
      setBursts(next);
    } catch {
      // Burst query errors do not corrupt or quarantine the write log.
    }
  }, []);

  const handleSelectTx = useCallback(
    (txId: number | null) => {
      const ed = editor.current;
      if (!ed) return;
      if (txId === null) {
        ed.exitReplay();
        setReplayTxId(null);
        onReplayChange?.(null);
      } else {
        const historical = replayDocAtTx(replayLog.current, txId);
        ed.enterReplay(historical);
        setReplayTxId(txId);
        onReplayChange?.({ txId });
      }
    },
    [onReplayChange],
  );

  const handleZoomChange = useCallback(
    (nextZoom: ScrubberZoom) => {
      setZoom(nextZoom);
      if (nextZoom === "l2") {
        void refreshBursts();
      }
      if (nextZoom === "l3") {
        void refreshLineage();
      }
    },
    [refreshBursts, refreshLineage],
  );

  /** A milestone: scrub the editor to its `tx_first` (read-only replay) AND open Ghost View on its paragraph. */
  const handleSelectMilestone = useCallback(
    (m: LineageMilestoneDto) => {
      handleSelectTx(m.txFirst);
      setGhost({ nodeId: m.nodeId, focusLineageId: m.lineageId });
    },
    [handleSelectTx],
  );

  useEffect(() => {
    let cancelled = false;
    setState("booting");
    (async () => {
      await ensureReady();
      if (cancelled) return;
      const storage = injectedStorage ?? selectStorage();
      storageRef.current = storage;
      const ok = await storage.ready();
      if (cancelled) return;
      if (!ok) {
        onStorageEvent({ type: "error", code: storage.openFailure() ?? "quarantined", message: "the storage vault did not open" });
      }
      const identity = ok ? await storage.identity() : null;
      if (cancelled) return;

      let d: A.Doc<StetDoc>;
      let genesis: LocalChange | null = null;
      let loadedSnapshot: Uint8Array | null = null;
      let loadedChanges: Uint8Array[] = [];

      if (identity) {
        hasVaultRef.current = true;
        docIdRef.current = identity.defaultDocId;
        const opts = { author: identity.humanPubkey };
        const loaded = await storage.loadDoc(identity.defaultDocId);
        if (cancelled) return;
        loadedSnapshot = loaded.snapshot;
        loadedChanges = loaded.changes;
        const base = loaded.snapshot ? A.load<StetDoc>(loaded.snapshot, opts) : A.init<StetDoc>(opts);
        if (loaded.snapshot !== null || loaded.changes.length > 0) {
          d = loaded.changes.length > 0 ? A.applyChanges(base, loaded.changes)[0] : base;
        } else {
          const before = base;
          d = initDoc(identity.defaultDocId, opts);
          genesis = { before, after: d, patches: [], tr: null };
        }
      } else {
        hasVaultRef.current = false;
        d = initDoc(newDocId());
        docIdRef.current = d.doc_id.toString();
      }

      // One DocRef for the life of the page: StrictMode mounts, unmounts and mounts again, and the second editor must see the same doc.
      doc.current ??= { doc: d };

      const recordStep = (bytes: Uint8Array, rows: readonly L1Row[]) => {
        replayLog.current = appendReplayStep(replayLog.current, bytes, rows);
        if (!cancelled) setPoints(replayLog.current.points);
      };

      if (identity) {
        if (loadedSnapshot !== null || loadedChanges.length > 0) {
          replayLog.current = buildReplayLog(loadedSnapshot, loadedChanges, identity.humanPubkey);
        } else if (doc.current.doc === d) {
          replayLog.current = emptyReplayLog();
        } else {
          replayLog.current = buildReplayLog(null, A.getAllChanges(doc.current.doc), identity.humanPubkey);
        }
      } else {
        replayLog.current = buildReplayLog(null, A.getAllChanges(doc.current.doc), null);
      }
      setPoints(replayLog.current.points);

      const onLocalChange = identity
        ? (c: LocalChange) =>
            persistChange(c, {
              storage,
              actorPubkey: identity.humanPubkey,
              now: Date.now,
              onRecordedStep: recordStep,
              onEvent: (e) => {
                onStorageEvent(e);
                if (!cancelled && e.type === "ack") {
                  void storage.l2Bursts(identity.defaultDocId, null, null).then(
                    (b) => {
                      if (!cancelled) setBursts(b);
                    },
                    () => undefined,
                  );
                }
              },
            })
        : (c: LocalChange) => {
            const bytes = A.getLastLocalChange(c.after);
            if (!bytes) return;
            const batch = deriveEvents(c, { actorPubkey: BROWSER_REPLAY_ACTOR, now: Date.now });
            recordStep(bytes, batch.rows);
          };

      if (genesis && doc.current.doc === d) onLocalChange(genesis);
      if (identity) {
        try {
          const initialBursts = await storage.l2Bursts(identity.defaultDocId, null, null);
          if (!cancelled) setBursts(initialBursts);
        } catch {
          // Ignore burst read failure on boot; write/load paths own storage status.
        }
      }
      if (cancelled || !host.current) return;
      editor.current = createEditor({ parent: host.current, doc: doc.current, onLocalChange, onOpenGhost: openGhostFromGutter });
      // A remounted editor (StrictMode) starts with no marks: give it the last ones we read.
      if (lineageMarks.current) editor.current.setLineageMarks(lineageMarks.current);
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
  }, [injectedStorage, onStorageEvent, openGhostFromGutter]);

  // Layer 3: read once the editor exists, then look again now and then (the worker writes out of band).
  useEffect(() => {
    if (state !== "ready" || !hasVaultRef.current) return;
    void refreshLineage();
    const timer = globalThis.setInterval(() => {
      void refreshLineage();
    }, LINEAGE_POLL_MS);
    return () => globalThis.clearInterval(timer);
  }, [state, refreshLineage]);

  // While viewing Bursts (L2) on a desktop vault with an unclosed L1 tail, poll gently so idle `pause` bursts appear.
  const lastPointTx = points.length > 0 ? points[points.length - 1]!.txId : 0;
  const lastBurstTx = bursts.length > 0 ? bursts[bursts.length - 1]!.txLast : 0;
  useEffect(() => {
    if (zoom !== "l2" || !hasVaultRef.current || lastPointTx <= lastBurstTx) return;
    const timer = globalThis.setInterval(() => {
      void refreshBursts();
    }, 1_000);
    return () => globalThis.clearInterval(timer);
  }, [zoom, lastPointTx, lastBurstTx, refreshBursts]);

  // The milestone whose Ghost View is open AND whose state the editor is currently replaying (so "selected" is true only
  // while it is true: returning to the frontier un-selects it, the open panel stays until it is closed).
  const selectedMilestoneId =
    milestones.find((m) => m.lineageId === ghost?.focusLineageId && m.txFirst === replayTxId)?.lineageId ?? null;
  const ghostStorage = storageRef.current;

  return (
    <>
      <div className="workspace-shell">
        <div className="editor-pane" ref={host} data-testid="editor" data-replaying={replayTxId !== null ? "true" : "false"}>
          {state === "failed" ? <p role="alert">The editor engine failed to start.</p> : null}
        </div>
        <Scrubber
          zoom={zoom}
          onZoomChange={handleZoomChange}
          points={points}
          bursts={bursts}
          milestones={milestones}
          selectedMilestoneId={selectedMilestoneId}
          onSelectMilestone={handleSelectMilestone}
          replayTxId={replayTxId}
          onSelectTx={handleSelectTx}
        />
      </div>
      {ghost && ghostStorage ? (
        <GhostView
          docId={docIdRef.current ?? ""}
          nodeId={ghost.nodeId}
          focusLineageId={ghost.focusLineageId}
          reader={ghostStorage}
          nowText={liveTextOf(doc.current?.doc, ghost.nodeId)}
          onClose={() => setGhost(null)}
          onOpenNode={(nodeId) => setGhost({ nodeId, focusLineageId: null })}
        />
      ) : null}
    </>
  );
}

/** The milestones are the same list (so the poll does not re-render the pane for nothing). */
function sameMilestones(a: readonly LineageMilestoneDto[], b: readonly LineageMilestoneDto[]): boolean {
  return (
    a.length === b.length &&
    a.every((m, i) => {
      const n = b[i]!;
      return m.lineageId === n.lineageId && m.txFirst === n.txFirst && m.classification === n.classification && m.highFriction === n.highFriction;
    })
  );
}

/** The paragraph's text in the live (frontier) document, or null when no live paragraph has that id. */
function liveTextOf(frontier: A.Doc<StetDoc> | undefined, nodeId: string): string | null {
  if (!frontier || typeof frontier.body !== "string") return null;
  const p = paraEntriesOf(frontier).find((e) => e.id === nodeId);
  return p ? frontier.body.slice(p.start, p.end) : null;
}
