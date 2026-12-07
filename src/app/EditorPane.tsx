import { useCallback, useEffect, useMemo, useRef, useState } from "react";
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
import { composeTasteContext } from "../core/taste/compose";
import { buildSnapshot, passDue, passNote, sweepNote, SUMMONED_SESSION } from "../core/agent/modes";
import type { AgentMode, AgentSessionView } from "../core/agent/modes";
import { STALE_COPY } from "../core/proposals/state";
import type { ProposalDto, ThreadDto } from "../core/proposals/state";
import type { ApplyResult } from "../editor/proposals";
import { selectStorage, StorageError } from "../storage";
import type { BurstDto, Storage } from "../storage";
import { GhostView } from "./GhostView";
import { Margin } from "./Margin";
import type { MarginHandlers, Outcome } from "./Margin";
import { buildMargin } from "./marginModel";
import type { ProposalCard, ThreadCard } from "./marginModel";
import { ModeBar } from "./Modes";
import { Scrubber } from "./Scrubber";
import type { ScrubberZoom } from "./Scrubber";
import type { ReplayStatus, StorageEvent } from "./status";

const BROWSER_REPLAY_ACTOR = "0".repeat(64);

/** Layer 3 rows arrive from a background worker, out of band, so the desktop pane looks again now and then. */
const LINEAGE_POLL_MS = 10_000;

/** How often an Active mode considers asking for a pass. `passDue` decides whether this tick actually asks. */
const AGENT_TICK_MS = 5_000;

/** Which paragraph Ghost View is open on, and (when it was opened from a milestone) which entry to show first. */
interface GhostTarget {
  nodeId: string;
  focusLineageId: string | null;
}

/** The words for a refused apply. Never "failed": the document was not touched, and the card says why. */
function refusalText(r: Extract<ApplyResult, { ok: false }>): string {
  switch (r.reason) {
    case "heads_changed":
    case "node_text_changed":
      return `${STALE_COPY[r.reason]} Nothing was applied. Recompute it.`;
    case "raced":
      return "The document changed while this was being applied, so nothing was applied. Try again.";
    case "replaying":
      return "You are replaying history. Return to the present before accepting: nothing is ever accepted from the past.";
    case "editor_not_in_sync":
      return "The editor is still catching up with a merge. Nothing was applied; try again in a moment.";
    case "invalid_text":
      return `Nothing was applied: ${r.detail}.`;
  }
}

/** A storage failure as a sentence for a card ("model: AI is off…" -> "AI is off…"). */
function sentence(e: unknown): string {
  if (e instanceof StorageError) return e.message.replace(/^[a-z_]+: /, "");
  return e instanceof Error ? e.message : String(e);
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

  // The margin (Phase 4 A). Rows come from the vault; staleness and card placement are computed from the live document
  // every render (`docVersion` says the document moved), never stored.
  const [proposals, setProposals] = useState<readonly ProposalDto[]>([]);
  const [threads, setThreads] = useState<readonly ThreadDto[]>([]);
  const [docVersion, setDocVersion] = useState(0);
  const [showHistory, setShowHistory] = useState(false);
  const [cursorNode, setCursorNode] = useState<string | null>(null);
  /** The latest local change's persistence, so a resolution can wait until the change it names is stored. */
  const lastPersist = useRef<Promise<boolean>>(Promise.resolve(true));

  // The margin agent (Phase 4 B). The mode lives in Rust's memory for this session (never in the document); this is its
  // mirror, read on mount and replaced by every answer. Pacing state is refs: it must not re-render anything.
  const [session, setSession] = useState<AgentSessionView>(SUMMONED_SESSION);
  const [agentNote, setAgentNote] = useState<string | null>(null);
  const [sweep, setSweep] = useState<{ running: boolean; note: string | null }>({ running: false, note: null });
  const lastEditMs = useRef<number | null>(null);
  const lastPassMs = useRef<number | null>(null);
  const passInFlight = useRef(false);

  const refreshMargin = useCallback(async () => {
    const s = storageRef.current;
    const docId = docIdRef.current;
    if (!s || !docId || !hasVaultRef.current) return;
    try {
      const [p, t] = await Promise.all([s.proposalList(docId), s.threadList(docId)]);
      setProposals(p);
      setThreads(t);
    } catch {
      // A margin read error never touches the write log; the margin keeps what it had.
    }
  }, []);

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
        ? (c: LocalChange) => {
            lastEditMs.current = Date.now();
            lastPersist.current = persistChange(c, {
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
            });
            if (!cancelled) setDocVersion((v) => v + 1);
          }
        : (c: LocalChange) => {
            lastEditMs.current = Date.now();
            const bytes = A.getLastLocalChange(c.after);
            if (!bytes) return;
            const batch = deriveEvents(c, { actorPubkey: BROWSER_REPLAY_ACTOR, now: Date.now });
            recordStep(bytes, batch.rows);
            if (!cancelled) setDocVersion((v) => v + 1);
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
      editor.current = createEditor({
        parent: host.current,
        doc: doc.current,
        onLocalChange,
        onOpenGhost: openGhostFromGutter,
        onCursorNode: (id) => {
          if (!cancelled) setCursorNode(id);
        },
      });
      void refreshMargin();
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
  }, [injectedStorage, onStorageEvent, openGhostFromGutter, refreshMargin]);

  // Layer 3 and the margin: read once the editor exists, then look again now and then (the lineage worker, and later the
  // agent's own proposals, write out of band).
  useEffect(() => {
    if (state !== "ready" || !hasVaultRef.current) return;
    void refreshLineage();
    void refreshMargin();
    const timer = globalThis.setInterval(() => {
      void refreshLineage();
      void refreshMargin();
    }, LINEAGE_POLL_MS);
    return () => globalThis.clearInterval(timer);
  }, [state, refreshLineage, refreshMargin]);

  // The agent's session (mode, muted recipes) lives in Rust for the life of the process: read it once the editor exists, so
  // a remounted pane shows what the author chose. A bridge that has no such command leaves the pane Summoned.
  useEffect(() => {
    if (state !== "ready" || !hasVaultRef.current) return;
    const s = storageRef.current;
    const docId = docIdRef.current;
    if (!s || !docId) return;
    let live = true;
    s.agentSession(docId).then(
      (v) => {
        if (live) setSession(v);
      },
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, [state]);

  // Active modes: now and then, when the author has been still, ask Rust for ONE pass. `passDue` is only pacing; whether a
  // pass may run a recipe at all is Rust's lookup of the mode in a table, so nothing here can reach a recipe the mode lacks.
  // The pass waits for the author's own pending write to be acknowledged first, so Rust already has the paragraphs and the
  // snapshot's heads are the ones a card's staleness will be measured against.
  const modeRef = useRef(session.mode);
  modeRef.current = session.mode;
  const replayingRef = useRef(false);
  replayingRef.current = replayTxId !== null;
  const sweepRunning = useRef(false);
  sweepRunning.current = sweep.running;
  useEffect(() => {
    if (state !== "ready" || !hasVaultRef.current || session.mode === "summoned") return;
    const tick = async () => {
      const s = storageRef.current;
      const docId = docIdRef.current;
      const live = doc.current?.doc;
      if (!s || !docId || !live) return;
      const decision = passDue({
        mode: modeRef.current,
        replaying: replayingRef.current,
        busy: passInFlight.current || sweepRunning.current,
        hasVault: hasVaultRef.current,
        nowMs: Date.now(),
        lastEditMs: lastEditMs.current,
        lastPassMs: lastPassMs.current,
      });
      if (!decision.run) return;
      passInFlight.current = true;
      lastPassMs.current = Date.now();
      try {
        if (!(await lastPersist.current)) return; // the author's last change did not save: do not read a half-stored document
        const result = await s.agentPass(buildSnapshot(doc.current?.doc ?? live, docId, replayingRef.current));
        setAgentNote(passNote(result));
        if (result.turn?.outcome === "card") await refreshMargin();
      } catch (e) {
        setAgentNote(sentence(e));
      } finally {
        passInFlight.current = false;
      }
    };
    const timer = globalThis.setInterval(() => void tick(), AGENT_TICK_MS);
    return () => globalThis.clearInterval(timer);
  }, [state, session.mode, refreshMargin]);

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

  // ---- the margin -------------------------------------------------------------------------------------------------
  const readOnly = replayTxId !== null;
  const frontier = doc.current?.doc;
  const margin = useMemo(
    () =>
      frontier
        ? buildMargin({ proposals, threads, doc: frontier, readOnly, showHistory, cursorNodeId: cursorNode, mutedRecipes: session.mutedRecipes })
        : { cards: [], hiddenCount: 0, total: 0 },
    // `docVersion` is the signal that the document moved: `frontier` is a mutable box's value, read fresh each render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [proposals, threads, frontier, docVersion, readOnly, showHistory, cursorNode, session.mutedRecipes],
  );
  const cursorInfo = useMemo(() => {
    if (!frontier || !cursorNode) return null;
    const i = paraEntriesOf(frontier).findIndex((p) => p.id === cursorNode);
    return i < 0 ? null : { nodeId: cursorNode, paraNumber: i + 1 };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [frontier, docVersion, cursorNode]);

  /** What the Main Writing Agent may be told about the author: the composed, already-filtered positive list. */
  const agentContext = useCallback(async (): Promise<string | null> => {
    const s = storageRef.current;
    const docId = docIdRef.current;
    if (!s || !docId) return null;
    try {
      const p = await s.tasteProfile(docId);
      const ctx = composeTasteContext(
        { docId, globalResetAt: p.settings.globalResetAtMs, docResetAt: p.settings.docResetAtMs },
        p.traits,
        p.rules,
        p.settings.docScope,
        Date.now(),
      );
      return ctx.positive.length > 0 ? ctx.positive.map((t) => `- ${t}`).join("\n") : null;
    } catch {
      return null; // no profile is not a reason to refuse an edit
    }
  }, []);

  const headsNow = () => (doc.current ? [...A.getHeads(doc.current.doc)] : []);

  /** Accept (`text` = proposed) or Modify (`text` = the author's version): ONE human-authored change, then the record of it. */
  const applyAndRecord = useCallback(
    async (c: ProposalCard, resolution: "accepted" | "modified", text: string): Promise<string | null> => {
      const ed = editor.current;
      const s = storageRef.current;
      if (!ed || !s) return "The editor is not ready.";
      const res = ed.applyProposal({
        proposalId: c.dto.proposalId,
        nodeId: c.dto.nodeId,
        baseHeads: c.dto.baseHeads,
        beforeText: c.dto.beforeText,
        text,
        modified: resolution === "modified",
      });
      if (!res.ok) {
        setDocVersion((v) => v + 1); // re-derive staleness now: the card turns to "stale" if that is why
        return refusalText(res);
      }
      // The change is in the document. The store refuses to record a resolution naming a change it has not seen, so wait
      // for the change (and its events) to be acknowledged first. Typing never waits on this: only this click does.
      if (!(await lastPersist.current)) {
        return "Your text was changed, but saving it failed, so the proposal was not marked resolved. Check the storage badge.";
      }
      try {
        await s.proposalResolve({
          proposal_id: c.dto.proposalId,
          resolution,
          final_text: resolution === "modified" ? text : null,
          change_hash: res.changeHash,
          observed_node_text: res.observedNodeText,
        });
      } catch (e) {
        void refreshMargin();
        return `Applied to your text, but recording it failed: ${sentence(e)}`;
      }
      await refreshMargin();
      return null;
    },
    [refreshMargin],
  );

  const run = useCallback(
    async (what: (s: Storage, docId: string) => Promise<unknown>): Promise<string | null> => {
      const s = storageRef.current;
      const docId = docIdRef.current;
      if (!s || !docId || !hasVaultRef.current) return "The margin needs the desktop app: nothing is stored in the browser.";
      try {
        await what(s, docId);
        await refreshMargin();
        return null;
      } catch (e) {
        void refreshMargin();
        return sentence(e);
      }
    },
    [refreshMargin],
  );

  // ---- the margin agent: mode, mutes, Whole-Work Upgrade ----------------------------------------------------------------
  /** Take an answer from Rust, or one sentence saying why not. */
  const agentCall = useCallback(async (what: (s: Storage, docId: string) => Promise<AgentSessionView>): Promise<string | null> => {
    const s = storageRef.current;
    const docId = docIdRef.current;
    if (!s || !docId || !hasVaultRef.current) return "The margin agent runs in the desktop app.";
    try {
      setSession(await what(s, docId));
      return null;
    } catch (e) {
      return sentence(e);
    }
  }, []);

  const onSetMode = useCallback(
    async (mode: AgentMode): Promise<string | null> => {
      // Allowed at any moment, replaying included: it takes effect on the next pass, never retroactively.
      const out = await agentCall((s, docId) => s.agentSetMode(docId, mode));
      if (out === null) {
        lastPassMs.current = null; // a new mode is worth a look soon (after the author is next idle)
        setAgentNote(null);
      }
      return out;
    },
    [agentCall],
  );

  const onUnmute = useCallback((recipe: AgentSessionView["mutedRecipes"][number]) => agentCall((s, docId) => s.agentSetRecipeMuted(docId, recipe, false)), [agentCall]);

  const onWholeWork = useCallback(
    async (profile: Exclude<AgentMode, "summoned">): Promise<string | null> => {
      const s = storageRef.current;
      const docId = docIdRef.current;
      const live = doc.current?.doc;
      if (!s || !docId || !live || !hasVaultRef.current) return "The margin agent runs in the desktop app.";
      if (replayingRef.current) return "You are replaying history. Return to the present first.";
      if (passInFlight.current || sweepRunning.current) return "The agent is already working on this document.";
      setSweep({ running: true, note: null });
      passInFlight.current = true;
      try {
        if (!(await lastPersist.current)) return "Your last change did not save yet, so the sweep did not start. Check the storage badge.";
        const result = await s.agentWholeWork(buildSnapshot(doc.current?.doc ?? live, docId, false), profile);
        setSweep({ running: false, note: sweepNote(result) });
        await refreshMargin();
        return null;
      } catch (e) {
        return sentence(e);
      } finally {
        passInFlight.current = false;
        setSweep((p) => ({ ...p, running: false }));
      }
    },
    [refreshMargin],
  );

  const onCancelSweep = useCallback(() => {
    const s = storageRef.current;
    const docId = docIdRef.current;
    if (s && docId) void s.agentCancel(docId).catch(() => undefined);
  }, []);

  const handlers: MarginHandlers = {
    onMuteRecipe: async (c): Outcome => {
      const t = c.dto.trigger;
      if (!t) return null;
      return agentCall((s, docId) => s.agentSetRecipeMuted(docId, t.recipe, true));
    },
    onAccept: (c): Outcome => applyAndRecord(c, "accepted", c.dto.proposedText),
    onModify: (c, finalText): Outcome => applyAndRecord(c, "modified", finalText),
    // Dismiss touches no part of the document: only the record, and the rejection event Layer 3 reads.
    onDismiss: (c): Outcome =>
      run((s) =>
        s.proposalResolve({ proposal_id: c.dto.proposalId, resolution: "dismissed", final_text: null, change_hash: null, observed_node_text: null }),
      ),
    onRecompute: async (c): Outcome => {
      if (c.anchor.status !== "live" || c.anchor.nodeId === null || c.anchor.text === null) {
        return "Its paragraph is gone, so there is nothing to recompute against.";
      }
      const nodeId = c.anchor.nodeId;
      const before = c.anchor.text;
      // The command inserts a row that names this paragraph, and it no longer queues behind the write chain: wait for the
      // change that made the paragraph (and its birth events) to be stored, or Rust refuses it for the wrong reason.
      if (!(await lastPersist.current)) {
        return "Your text changed, but saving it failed, so the agent was not asked. Check the storage badge.";
      }
      const base = headsNow();
      const context = await agentContext();
      return run((s) => s.proposalRecompute({ proposal_id: c.dto.proposalId, node_id: nodeId, base_heads: base, before_text: before, context }));
    },
    onReply: (c: ThreadCard, body, parentMsgId): Outcome =>
      run((s) => s.threadReply(c.dto.threadId, body, parentMsgId ? [parentMsgId] : [])),
    onThreadStatus: (c: ThreadCard, status): Outcome => run((s) => s.threadSetStatus(c.dto.threadId, status)),
    onMove: (c: ThreadCard): Outcome => {
      if (!cursorInfo) return Promise.resolve("Put the cursor in the paragraph you want to move it to.");
      return run((s) => s.threadMove(c.dto.threadId, cursorInfo.nodeId));
    },
    onComment: (body): Outcome => {
      if (!cursorInfo) return Promise.resolve("Put the cursor in a paragraph first.");
      return run((s, docId) => s.threadCreate(docId, cursorInfo.nodeId, body));
    },
    onAsk: async (instruction): Outcome => {
      const info = cursorInfo;
      const text = info ? liveTextOf(doc.current?.doc, info.nodeId) : null;
      if (!info || text === null) return "Put the cursor in a paragraph first.";
      // Same reason as Recompute: this call is off the write chain and names a fresh paragraph.
      if (!(await lastPersist.current)) {
        return "Your text changed, but saving it failed, so the agent was not asked. Check the storage badge.";
      }
      const base = headsNow();
      const context = await agentContext();
      return run((s, docId) =>
        s.proposalRequest({ doc_id: docId, node_id: info.nodeId, thread_id: null, instruction, base_heads: base, before_text: text, context }),
      );
    },
    onFocusNode: (nodeId) => {
      const p = nodeId ? editor.current?.paragraphs().find((e) => e.id === nodeId) : undefined;
      editor.current?.setMarginFocus(p ? { start: p.start, end: p.end } : null);
    },
  };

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
      <Margin
        model={margin}
        readOnly={readOnly}
        showHistory={showHistory}
        onToggleHistory={() => setShowHistory((v) => !v)}
        cursor={cursorInfo}
        unavailable={state === "ready" && !hasVaultRef.current ? "Notes are kept in the desktop app's vault; the browser build stores nothing." : null}
        handlers={handlers}
        modeBar={
          <ModeBar
            session={session}
            unavailable={state === "ready" && !hasVaultRef.current ? "The margin agent runs in the desktop app; the browser build has none." : null}
            replaying={readOnly}
            note={agentNote}
            sweep={sweep}
            onSetMode={onSetMode}
            onUnmute={onUnmute}
            onWholeWork={onWholeWork}
            onCancelSweep={onCancelSweep}
          />
        }
      />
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
