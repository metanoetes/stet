// @vitest-environment node
// Pure Layer 1 event derivation tests (S5 §1).
// Runs in Vitest's `node` environment: no DOM, no Tauri, no network, no wall clock.
import * as A from "@automerge/automerge/slim";
import { EditorSelection } from "@codemirror/state";
import type { DatabaseSync } from "node:sqlite";
import { beforeAll, describe, expect, it } from "vitest";
import { ensureReady } from "../../automerge/init";
import { DOC_ID, HUMAN_A } from "../../automerge/testkit";
import { initDoc, plainAnchors } from "../schema/doc";
import type { StetDoc } from "../schema/doc";
import { recordedPeer, seededMint } from "../../editor/testkit";
import {
  PHASE1_OP_TYPES,
  patchesToL1Events,
  preEntriesOf,
  rangesFromPatches,
  rebuildAll,
  rebuildEvents,
  replayChange,
} from "./index";
import type { EventsBatch, OpType } from "./index";

let migrationSql = "";
let Database: typeof DatabaseSync;

function hexToBytes(hex: string): Uint8Array {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  return out;
}

beforeAll(async () => {
  await ensureReady();
  const fs = await import(/* @vite-ignore */ "node:fs");
  migrationSql = fs.readFileSync("src-tauri/migrations/0001_init.sql", "utf8");
  Database = (await import(/* @vite-ignore */ "node:sqlite")).DatabaseSync;
});

describe("Phase 1 op_type boundary", () => {
  it("excludes Phase 4 proposal resolution ops at both type and value levels", () => {
    // Deliberate compile_fail checks: Phase 4 op_types must not be assignable to Phase 1's OpType.
    // @ts-expect-error deliberate: 'accept' belongs to Phase 4 and must not be producible by the deriver
    const _accept: OpType = "accept";
    // @ts-expect-error deliberate: 'modify' belongs to Phase 4 and must not be producible by the deriver
    const _modify: OpType = "modify";
    // @ts-expect-error deliberate: 'dismiss' belongs to Phase 4 and must not be producible by the deriver
    const _dismiss: OpType = "dismiss";
    void _accept;
    void _modify;
    void _dismiss;

    expect(PHASE1_OP_TYPES).toEqual(["insert", "delete", "replace", "paste", "cut", "split", "merge"]);
    for (const forbidden of ["accept", "modify", "dismiss", "focus"]) {
      expect(PHASE1_OP_TYPES).not.toContain(forbidden);
    }
  });
});

describe("rangesFromPatches", () => {
  it("reconstructs multi-range edits even when an earlier range shrinks the text", () => {
    // Pre-edit: "hello world" (11 chars). Range 0 replaces [0,5) "hello" -> "hi" (len 2, delta -3).
    // Range 1 replaces [6,11) "world" -> "there" (at post-range-0 index 3).
    const cmStyle: A.Patch[] = [
      { action: "del", path: ["body", 0], length: 5 },
      { action: "splice", path: ["body", 0], value: "hi" },
      { action: "del", path: ["body", 3], length: 5 },
      { action: "splice", path: ["body", 3], value: "there" },
    ];
    // Automerge diff style: splice before del, and reverse op order.
    const diffStyleReverse: A.Patch[] = [
      { action: "splice", path: ["body", 6], value: "there" },
      { action: "del", path: ["body", 11], length: 5 },
      { action: "splice", path: ["body", 0], value: "hi" },
      { action: "del", path: ["body", 2], length: 5 },
    ];
    const expected = [
      { fromA: 0, toA: 5, fromB: 0, toB: 2, deleted: "", inserted: "hi" },
      { fromA: 6, toA: 11, fromB: 3, toB: 8, deleted: "", inserted: "there" },
    ];
    expect(rangesFromPatches(cmStyle)).toEqual(expected);
    expect(rangesFromPatches(diffStyleReverse)).toEqual(expected);
  });

  it("coalesces multi-chunk deletes/splices at the same gap and rejects 'put' on body", () => {
    const chunked: A.Patch[] = [
      { action: "del", path: ["body", 2], length: 2 },
      { action: "del", path: ["body", 2], length: 3 },
      { action: "splice", path: ["body", 2], value: "AB" },
      { action: "splice", path: ["body", 4], value: "C" },
    ];
    expect(rangesFromPatches(chunked)).toEqual([{ fromA: 2, toA: 7, fromB: 2, toB: 5, deleted: "", inserted: "ABC" }]);

    expect(() => rangesFromPatches([{ action: "put", path: ["body"], value: "bad" } as unknown as A.Patch])).toThrow(/put/);
    expect(() => rangesFromPatches([{ action: "put", path: ["body", 0], value: "x" }])).toThrow(/put/);
  });
});

describe("patchesToL1Events — purity, determinism, and op_type mapping", () => {
  it("is pure and deterministic: two calls on the same multi-node patch set produce identical rows and ord", () => {
    const mint = seededMint(101);
    const ref = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    const { peer, log } = recordedPeer(ref, { mint }, HUMAN_A);

    peer.port.dispatch({ changes: { from: 0, insert: "alpha one\n\nbeta two\n\ngamma three" } });
    // Multi-cursor edit touching paragraph 1 and paragraph 3 in one transaction.
    const text = peer.port.text;
    const p1Pos = text.indexOf("one");
    const p3Pos = text.indexOf("three");
    peer.port.dispatch({
      changes: [
        { from: p1Pos, to: p1Pos + 3, insert: "ONE" },
        { from: p3Pos, insert: "VERY " },
      ],
      selection: EditorSelection.create([EditorSelection.cursor(p1Pos + 3), EditorSelection.cursor(p3Pos + 5)]),
    });

    const multi = log[log.length - 1]!;
    const ctx = {
      actorPubkey: HUMAN_A,
      tMs: 42_000,
      nodeMap: {
        text: multi.c.before.body,
        paras: preEntriesOf(multi.c.before),
        anchors: plainAnchors(multi.c.before),
      },
    };
    const first = patchesToL1Events(multi.c.after, multi.c.patches, ctx);
    const second = patchesToL1Events(multi.c.after, multi.c.patches, ctx);

    expect(first).toEqual(second);
    expect(first.rows).toHaveLength(2);
    expect(first.rows.map((r) => r.ord)).toEqual([0, 1]);
    expect(first.rows[0]!.node_id).not.toBe(first.rows[1]!.node_id);
    expect(first.rows.map((r) => r.op_type)).toEqual(["replace", "insert"]);
    expect(first.rows.map((r) => r.t_ms)).toEqual([42_000, 42_000]);

    // Changing the injected clock changes ONLY t_ms (no hidden Date.now() dependency).
    const later = patchesToL1Events(multi.c.after, multi.c.patches, { ...ctx, tMs: 99_999 });
    expect(later.rows.map((r) => ({ ...r, t_ms: 42_000 }))).toEqual(first.rows);
    expect(later.rows.map((r) => r.t_ms)).toEqual([99_999, 99_999]);

    peer.session.detach();
  });

  it("maps every S4 edit kind to the right Phase 1 op_type and never emits Phase 4 ops", () => {
    const mint = seededMint(202);
    const ref = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    const { peer, log } = recordedPeer(ref, { mint }, HUMAN_A);

    // 1. insert (initial paragraph birth)
    peer.port.dispatch({ changes: { from: 0, insert: "alpha beta" } });
    expect(log.at(-1)!.batch.rows.map((r) => r.op_type)).toEqual(["insert"]);
    expect(log.at(-1)!.batch.births.map((b) => b.born_kind)).toEqual(["init"]);

    // 2. split (Enter after "alpha")
    peer.port.dispatch({ changes: { from: 5, insert: "\n\n" } });
    expect(log.at(-1)!.batch.rows.map((r) => r.op_type)).toEqual(["split"]);
    expect(log.at(-1)!.batch.births).toHaveLength(1);
    expect(log.at(-1)!.batch.births[0]!.born_kind).toBe("split");
    expect(log.at(-1)!.batch.births[0]!.parent_id).toBe(log[0]!.batch.births[0]!.node_id);

    // 3. merge (Backspace across the paragraph break)
    peer.port.dispatch({ changes: { from: 5, to: 7, insert: "" } });
    expect(log.at(-1)!.batch.rows.map((r) => r.op_type)).toEqual(["merge"]);
    expect(log.at(-1)!.batch.ends).toHaveLength(1);
    expect(log.at(-1)!.batch.ends[0]!.end_kind).toBe("merged");

    // 4. replace (in-paragraph replacement)
    peer.port.dispatch({ changes: { from: 0, to: 5, insert: "ALPHA" } });
    expect(log.at(-1)!.batch.rows.map((r) => r.op_type)).toEqual(["replace"]);

    // 5. paste (new block with userEvent input.paste)
    peer.port.dispatch({
      changes: { from: peer.port.text.length, insert: "\n\ngamma\n\ndelta" },
      userEvent: "input.paste",
    });
    expect(log.at(-1)!.batch.rows.map((r) => r.op_type)).toEqual(["paste"]);
    expect(log.at(-1)!.batch.births.every((b) => b.born_kind === "paste")).toBe(true);

    // 6. delete — whole middle paragraph "gamma", including separator-taking span [sep+gamma+sep)
    const beforeDel = peer.port.text; // "ALPHA beta\n\ngamma\n\ndelta"
    const gStart = beforeDel.indexOf("gamma");
    const gammaId = preEntriesOf(peer.ref.doc).find((p) => p.start === gStart)!.id;
    peer.port.dispatch({ changes: { from: gStart - 1, to: gStart + 6, insert: "" } }); // "\ngamma\n", like S4's [11,18)
    expect(log.at(-1)!.batch.rows).toHaveLength(1);
    expect(log.at(-1)!.batch.rows[0]!.op_type).toBe("delete");
    expect(log.at(-1)!.batch.rows[0]!.node_id).toBe(gammaId);
    expect(log.at(-1)!.batch.ends).toEqual([{ node_id: gammaId, end_kind: "deleted", merged_into: null, end_row: 0 }]);

    // 7. cut (userEvent delete.cut)
    const dStart = peer.port.text.indexOf("delta");
    peer.port.dispatch({ changes: { from: dStart, to: dStart + 5, insert: "" }, userEvent: "delete.cut" });
    expect(log.at(-1)!.batch.rows.map((r) => r.op_type)).toEqual(["cut"]);

    // Invariant across the entire session: only Phase 1 op_types ever appeared.
    const allowed = new Set<string>(PHASE1_OP_TYPES);
    for (const entry of log) {
      for (const row of entry.batch.rows) {
        expect(allowed.has(row.op_type)).toBe(true);
        expect(["accept", "modify", "dismiss"]).not.toContain(row.op_type);
      }
    }

    peer.session.detach();
  });

  it("rejects malformed actorPubkey", () => {
    const d = initDoc(DOC_ID, { author: HUMAN_A });
    expect(() =>
      patchesToL1Events(d, [], {
        actorPubkey: "not-hex",
        tMs: 1,
        nodeMap: { text: "", paras: [], anchors: {} },
      }),
    ).toThrow(/actorPubkey/);
  });
});

describe("rebuild_equals_incremental", () => {
  it("deriving from stored am_changes bytes alone produces the exact same EventsBatches as the incremental path", () => {
    const mint = seededMint(303);
    // Capture the genesis change too, just as EditorPane persists it before mounting the editor.
    const genesisDoc = initDoc(DOC_ID, { author: HUMAN_A });
    const genesisBytes = A.getLastLocalChange(genesisDoc)!;
    const genesisBatch = patchesToL1Events(genesisDoc, [], {
      actorPubkey: HUMAN_A,
      tMs: 1000,
      nodeMap: { text: "", paras: [], anchors: {} },
    });

    const ref = { doc: genesisDoc };
    const { peer, log } = recordedPeer(ref, { mint }, HUMAN_A);

    // Exercise every structural & inline transition whose evidence lives in the CRDT:
    // 1. initial typing (insert + init birth)
    peer.port.dispatch({ changes: { from: 0, insert: "First paragraph of the essay." } });
    // 2. inline insert at end
    peer.port.dispatch({ changes: { from: peer.port.text.length, insert: " Second sentence." } });
    // 3. Enter mid-paragraph (split + tail birth with parent_id)
    peer.port.dispatch({ changes: { from: peer.port.text.indexOf("Second"), insert: "\n\n" } });
    // 4. paste a new block at the end (born: 'paste' is written to doc.anchors, so rebuild sees 'paste' too)
    peer.port.dispatch({
      changes: { from: peer.port.text.length, insert: "\n\nA pasted third block.\n\nA pasted fourth block." },
      userEvent: "input.paste",
    });
    // 5. multi-range edit across two paragraphs in a single transaction (shrinking first range + growing second)
    const p1 = peer.port.text.indexOf("paragraph");
    const p3 = peer.port.text.indexOf("third");
    peer.port.dispatch({
      changes: [
        { from: p1, to: p1 + "paragraph".length, insert: "part" },
        { from: p3, to: p3 + "third".length, insert: "3rd-expanded" },
      ],
    });
    // 6. Backspace merge across the first separator (merge + end_kind='merged')
    const sep = peer.port.text.indexOf("\n\n");
    peer.port.dispatch({ changes: { from: sep, to: sep + 2, insert: " " } });
    // 7. whole-paragraph delete taking surrounding newline separator (delete + end_kind='deleted')
    const fourthAt = peer.port.text.indexOf("\n\nA pasted fourth block.");
    peer.port.dispatch({ changes: { from: fourthAt, to: peer.port.text.length, insert: "" } });
    // 8. rewrite an entire surviving block in one replace
    const thirdAt = peer.port.text.indexOf("A pasted 3rd-expanded block.");
    peer.port.dispatch({
      changes: { from: thirdAt, to: peer.port.text.length, insert: "Completely rewritten closing paragraph." },
    });

    const incrementalBatches: EventsBatch[] = [genesisBatch, ...log.map((x) => x.batch)];
    const storedChanges: { bytes: Uint8Array; tMs: number }[] = [
      { bytes: genesisBytes, tMs: 1000 },
      ...log.map((x) => ({ bytes: x.desc.bytes, tMs: x.desc.meta.ingested_ms })),
    ];

    // Rebuild strictly from the raw change bytes + ingested_ms + actorPubkey (no CM state, no editor maps).
    let replayDoc = A.init<StetDoc>();
    const rebuiltBatches: EventsBatch[] = storedChanges.map(({ bytes, tMs }) => {
      const step = replayChange(replayDoc, bytes);
      replayDoc = step.after;
      return rebuildEvents(step, { actorPubkey: HUMAN_A, tMs });
    });

    expect(replayDoc.body).toBe(peer.ref.doc.body);
    expect(rebuiltBatches).toEqual(incrementalBatches);

    // Also verify `rebuildAll` over the final document agrees with causal replay.
    const all = rebuildAll(peer.ref.doc, {
      actorPubkey: HUMAN_A,
      tMs: (i) => storedChanges[i]!.tMs,
    });
    expect(all.batches).toEqual(incrementalBatches);

    // And verify the batches satisfy the real 0001_init.sql schema (FKs + CHECKs) on SQLite.
    const db = new Database(":memory:");
    db.exec("PRAGMA foreign_keys = ON;");
    db.exec(migrationSql);
    db.prepare("INSERT INTO docs (doc_id, created_ms) VALUES (?, ?)").run(DOC_ID, 1000);
    const pubkeyBytes = hexToBytes(HUMAN_A);

    storedChanges.forEach(({ bytes, tMs }, idx) => {
      const m = A.decodeChange(bytes);
      db.prepare(
        `INSERT INTO am_changes (hash, doc_id, actor, seq, author, am_time_s, bytes, ingest_ord, ingested_ms)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      ).run(
        hexToBytes(m.hash),
        DOC_ID,
        hexToBytes(m.actor),
        m.seq,
        m.author ? hexToBytes(m.author) : null,
        m.time,
        bytes,
        idx + 1,
        tMs,
      );
      const b = rebuiltBatches[idx]!;
      db.exec("BEGIN; PRAGMA defer_foreign_keys = ON;");
      const txIds: number[] = [];
      for (const r of b.rows) {
        const res = db
          .prepare(
            `INSERT INTO l1_events (doc_id, kind, change_hash, ord, t_ms, actor_pubkey, node_id, op_type, chars_ins, chars_del, inserted, deleted)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
          )
          .run(
            DOC_ID,
            r.kind,
            hexToBytes(r.change_hash),
            r.ord,
            r.t_ms,
            pubkeyBytes,
            r.node_id,
            r.op_type,
            r.chars_ins,
            r.chars_del,
            r.inserted,
            r.deleted,
          );
        txIds.push(Number(res.lastInsertRowid));
      }
      const latestTx = () =>
        Number((db.prepare("SELECT COALESCE(MAX(tx_id), 0) AS m FROM l1_events").get() as { m: number }).m);
      for (const n of b.births) {
        const bornTx = n.born_row !== null ? txIds[n.born_row]! : latestTx();
        db.prepare("INSERT INTO nodes (node_id, doc_id, born_kind, born_tx, parent_id) VALUES (?, ?, ?, ?, ?)").run(
          n.node_id,
          DOC_ID,
          n.born_kind,
          bornTx,
          n.parent_id,
        );
      }
      for (const e of b.ends) {
        const endTx = e.end_row !== null ? txIds[e.end_row]! : latestTx();
        db.prepare("UPDATE nodes SET end_kind = ?, end_tx = ?, merged_into = ? WHERE node_id = ?").run(
          e.end_kind,
          endTx,
          e.merged_into,
          e.node_id,
        );
      }
      db.exec("COMMIT;");
    });

    const rowCount = (db.prepare("SELECT count(*) AS c FROM l1_events").get() as { c: number }).c;
    const expectedRows = incrementalBatches.reduce((sum, b) => sum + b.rows.length, 0);
    expect(rowCount).toBe(expectedRows);
    expect(rowCount).toBeGreaterThanOrEqual(8);
    db.close();
    peer.session.detach();
  });

  it("documents the sole CM-only signal: an in-paragraph paste/cut has no anchor birth, so rebuild sees insert/delete", () => {
    const mint = seededMint(404);
    const ref = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    const { peer, log } = recordedPeer(ref, { mint }, HUMAN_A);

    peer.port.dispatch({ changes: { from: 0, insert: "hello " } });
    peer.port.dispatch({ changes: { from: 6, insert: "world" }, userEvent: "input.paste" });

    const inc = log.at(-1)!;
    expect(inc.batch.rows[0]!.op_type).toBe("paste");

    const step = replayChange(inc.c.before, inc.desc.bytes);
    const reb = rebuildEvents(step, { actorPubkey: HUMAN_A, tMs: inc.desc.meta.ingested_ms });
    expect(reb.rows[0]!.op_type).toBe("insert");
    expect({ ...reb.rows[0]!, op_type: "paste" }).toEqual(inc.batch.rows[0]);

    peer.session.detach();
  });
});
