// @vitest-environment node
// Schema acceptance for the lineage rows, in the NODE environment: the real src-tauri/migrations/0001_init.sql applied to
// an in-memory SQLite (node:sqlite), rows written the way the Layer 1 deriver (S5) will write them (INSERT at birth,
// UPDATE when the anchor ends), driven by the PURE planner, which needs no DOM. That is why this file can live in node:
// the jsdom editor test (src/editor/lineage.test.ts) cannot import node:* built-ins, so the two files split the contract.
//
// What this proves that the editor test cannot: SQLite's FKs and both CHECKs accept the rows, and reject bad ones.
// What it does NOT prove (the editor test does): that an Enter keypress yields exactly ONE Automerge change. Here the
// "same change" property is the planner's: a split's `born`+`parent` come out of the same `planTransition` call as the edit.
import { beforeAll, describe, expect, it } from "vitest";
import { carriers, origin } from "./index";
import type { NodeRow } from "./index";
import { NodeLedger, PureEditor, nid } from "./testutil";
import type { LedgerRow } from "./testutil";
import type { NodeId } from "../schema/doc";

import type { DatabaseSync } from "node:sqlite";

const DOC_ID = "0123456789abcdef0123456789abcdef";
let migration = "";
let Database: typeof DatabaseSync;

beforeAll(async () => {
  // Dynamic and @vite-ignore: Node built-ins are never bundled, in any Vite environment.
  const fs = await import(/* @vite-ignore */ "node:fs");
  migration = fs.readFileSync("src-tauri/migrations/0001_init.sql", "utf8"); // relative to the repo root (Vitest's cwd)
  Database = (await import(/* @vite-ignore */ "node:sqlite")).DatabaseSync;
});

const dbs: DatabaseSync[] = [];
function freshDb(): DatabaseSync {
  const db = new Database(":memory:");
  dbs.push(db);
  db.exec(migration);
  db.prepare("INSERT INTO docs (doc_id, title, created_ms) VALUES (?, '', 0)").run(DOC_ID);
  return db;
}

/** A pure editor whose every step is mirrored into SQLite exactly as the deriver would. */
function rig(text: string) {
  const db = freshDb();
  const ed = new PureEditor(text);
  const ledger = new NodeLedger();
  let tx = 0;
  const derive = () => {
    const { inserts, ends } = ledger.step(ed.rows(), ++tx);
    for (const r of inserts) {
      db.prepare("INSERT INTO nodes (node_id, doc_id, born_kind, born_tx, parent_id) VALUES (?, ?, ?, ?, ?)").run(r.node_id, DOC_ID, r.born_kind, r.born_tx, r.parent_id);
    }
    for (const r of ends) {
      db.prepare("UPDATE nodes SET end_kind = ?, end_tx = ?, merged_into = ? WHERE node_id = ?").run(r.end_kind, r.end_tx, r.merged_into, r.node_id);
    }
  };
  const rows = () => db.prepare("SELECT node_id, born_kind, parent_id, end_kind, merged_into FROM nodes ORDER BY node_id").all() as unknown as NodeRow[];
  const row = (id: string) => db.prepare("SELECT * FROM nodes WHERE node_id = ?").get(id) as Record<string, unknown> | undefined;
  derive(); // the load
  return { db, ed, ledger, derive, rows, row };
}

describe("the nodes table accepts the lineage rows the planner produces", () => {
  it("sanity: the real migration is loaded, foreign keys are on, and the nodes table is the one the CHECKs live on", () => {
    const db = freshDb();
    expect((db.prepare("PRAGMA foreign_keys").get() as Record<string, unknown>)["foreign_keys"]).toBe(1);
    expect(String((db.prepare("SELECT sql FROM sqlite_master WHERE name = 'nodes'").get() as Record<string, unknown>)["sql"])).toContain("merged_into IS NOT NULL");
  });

  it("lineage::split_writes_parent_in_the_same_change", () => {
    const r = rig("alpha beta\n\nomega");
    const [a] = r.ed.ids();
    const plan = r.ed.edit([{ from: 5, insert: "\n\n" }]); // Enter in the middle of "alpha beta"

    // one planner call: the edit and the tail's birth come out together, with the source as parent and a witness on the tail
    const born = plan.ops.filter((o) => o.op === "born");
    expect(born).toHaveLength(1);
    expect(born[0]).toMatchObject({ op: "born", born: "split", parent: a, at: 8 }); // 8 = "b" of " beta"
    expect(r.ed.text[8]).toBe("b");
    expect(plan.ops.filter((o) => o.op !== "born")).toEqual([]); // nothing else happened to anyone

    r.derive();
    const tail = born[0]!.op === "born" ? born[0]!.id : "";
    expect(r.row(tail)).toMatchObject({ node_id: tail, born_kind: "split", parent_id: a, end_kind: null, end_tx: null, merged_into: null });
    expect(r.row(a!)).toMatchObject({ parent_id: null, end_kind: null });
  });

  it("lineage::merge_writes_merged_into  (and a whole-paragraph delete is `deleted`, never `merged`)", () => {
    const r = rig("alpha\n\nbeta\n\ngamma");
    const [a, b, c] = r.ed.ids();

    r.ed.edit([{ from: 6, to: 7 }]); // Backspace at the start of "beta"
    r.derive();
    expect(r.row(b!)).toMatchObject({ end_kind: "merged", merged_into: a });
    expect(typeof r.row(b!)?.["end_tx"]).toBe("number");
    expect(r.row(a!)).toMatchObject({ end_kind: null, end_tx: null, merged_into: null });

    r.ed.edit([{ from: r.ed.text.indexOf("gamma"), to: r.ed.text.indexOf("gamma") + 5 }]); // select "gamma", Delete
    r.derive();
    expect(r.row(c!)).toMatchObject({ end_kind: "deleted", merged_into: null });
    expect(typeof r.row(c!)?.["end_tx"]).toBe("number");
    expect(r.rows().filter((x) => x.end_kind === "merged").map((x) => x.node_id)).toEqual([b]);
    expect(r.rows().filter((x) => x.end_kind === "deleted").map((x) => x.node_id)).toEqual([c]);
  });

  it("lineage::walk_resolves_for_both_halves_of_a_split  (rows read back FROM SQLite)", () => {
    const r = rig("alpha beta\n\nomega");
    const [P, O] = r.ed.ids() as [NodeId, NodeId];
    const walk = (id: NodeId) => ({ origin: origin(r.rows(), id), carriers: carriers(r.rows(), id) });

    // --- split "alpha beta" into "alpha" and " beta"
    r.ed.edit([{ from: 5, insert: "\n\n" }]);
    r.derive();
    const T = r.ed.ids()[1]!;
    expect(walk(P).carriers).toEqual([P, T].sort());
    expect(walk(P).origin).toEqual([P]);
    expect(walk(T).carriers).toEqual([T]);
    expect(walk(T).origin).toEqual([T, P]); // the tail's pre-split history is reachable
    expect([r.ed.textOf(P), r.ed.textOf(T)]).toEqual(["alpha", " beta"]);

    // --- Backspace at the tail's start joins the halves again
    r.ed.edit([{ from: 6, to: 7 }]);
    r.derive();
    expect(r.ed.text).toBe("alpha\n beta\n\nomega");
    expect(walk(T).carriers).toEqual([P]);
    expect(walk(P).carriers).toEqual([P]);
    expect(walk(T).origin).toEqual([T, P]);
    expect(r.ed.textOf(P)).toBe("alpha\n beta"); // both halves of the original text, in the one carrier

    // --- delete the unrelated last paragraph
    const at = r.ed.text.indexOf("omega");
    r.ed.edit([{ from: at, to: at + 5 }]);
    r.derive();
    expect(walk(O).carriers).toEqual([]); // honest: that text is gone
    expect(walk(P).carriers).toEqual([P]); // non-empty for BOTH halves
    expect(walk(T).carriers).toEqual([P]);

    // every node ever written: its origin starts at itself and ends on rows that exist
    for (const row of r.rows()) {
      const o = origin(r.rows(), row.node_id);
      expect(o[0]).toBe(row.node_id);
      for (const id of o) expect(r.row(id)).toBeDefined();
    }
  });

  it("control: with parent_id stripped the same walk is blank for the tail (what the contract test would catch)", () => {
    const r = rig("alpha beta");
    const [P] = r.ed.ids() as [NodeId];
    r.ed.edit([{ from: 5, insert: "\n\n" }]);
    r.derive();
    const T = r.ed.ids()[1]!;
    const stripped = r.rows().map((x) => ({ ...x, parent_id: null }));
    expect(origin(stripped, T)).toEqual([T]);
    expect(carriers(stripped, P)).toEqual([P]);
    expect(origin(r.rows(), T)).toEqual([T, P]);
  });

  it("cut then paste within the TTL: a `move` node whose parent is the cut node; the cut node is `deleted`", () => {
    const r = rig("alpha\n\nbeta\n\ngamma");
    const [a, b, c] = r.ed.ids() as [NodeId, NodeId, NodeId];
    r.ed.now = 1_000;
    r.ed.edit([{ from: 7, to: 11 }], { cut: true });
    r.derive();
    r.ed.now = 11_000; // 10 s later
    r.ed.edit([{ from: r.ed.text.length, insert: "\n\nbeta" }], { paste: true });
    r.derive();
    const moved = r.ed.ids().find((id) => ![a, b, c].includes(id))!;
    expect(r.row(moved)).toMatchObject({ born_kind: "move", parent_id: b });
    expect(r.row(b)).toMatchObject({ end_kind: "deleted", merged_into: null });
    expect(origin(r.rows(), moved)).toEqual([moved, b]);
    expect(carriers(r.rows(), b)).toEqual([moved]);
  });

  it("the full sequence in one database: split -> merge -> delete -> cut/paste, every row accepted, rows equal the ledger", () => {
    const r = rig("alpha beta\n\ngamma\n\nomega");
    r.ed.edit([{ from: 5, insert: "\n\n" }]);
    r.derive();
    r.ed.edit([{ from: 6, to: 7 }]);
    r.derive();
    const g = r.ed.text.indexOf("gamma");
    r.ed.edit([{ from: g, to: g + 5 }]);
    r.derive();
    r.ed.now = 1_000;
    const o = r.ed.text.indexOf("omega");
    r.ed.edit([{ from: o, to: o + 5 }], { cut: true });
    r.derive();
    r.ed.now = 2_000;
    r.ed.edit([{ from: r.ed.text.length, insert: "\n\nomega" }], { paste: true });
    r.derive();

    expect(r.rows()).toEqual(r.ledger.rows().map(({ node_id, born_kind, parent_id, end_kind, merged_into }) => ({ node_id, born_kind, parent_id, end_kind, merged_into })));
    expect(r.rows().map((x) => x.born_kind).sort()).toEqual(["init", "init", "init", "move", "split"]);
    expect(r.rows().map((x) => x.end_kind ?? "alive").sort()).toEqual(["alive", "alive", "deleted", "deleted", "merged"]);
  });
});

describe("the schema rejects malformed lineage rows (so acceptance above is not vacuous)", () => {
  const seeded = () => {
    const r = rig("one\n\ntwo");
    r.ed.edit([{ from: 3, to: 4 }]); // a merges b: gives us a live node `a` and an ended `b`
    r.derive();
    const [a, b] = ["a", "b"].map((s) => nid(s));
    return { ...r, a: a!, b: b! };
  };
  const insert = (db: DatabaseSync, id: string, parent: string | null, born = "split") =>
    db.prepare("INSERT INTO nodes (node_id, doc_id, born_kind, born_tx, parent_id) VALUES (?, ?, ?, 1, ?)").run(id, DOC_ID, born, parent);

  it("control: a well-formed child row is accepted", () => {
    const { db, a } = seeded();
    expect(() => insert(db, nid("ok"), a)).not.toThrow();
  });

  it("CHECK (end_kind = 'merged') = (merged_into IS NOT NULL): merged without a target, and a target without merged, both fail", () => {
    const { db, a } = seeded();
    const t = nid("t");
    insert(db, t, a);
    expect(() => db.prepare("UPDATE nodes SET end_kind = 'merged', end_tx = 9 WHERE node_id = ?").run(t)).toThrow(/CHECK constraint failed/);
    expect(() => db.prepare("UPDATE nodes SET end_kind = 'deleted', end_tx = 9, merged_into = ? WHERE node_id = ?").run(a, t)).toThrow(/CHECK constraint failed/);
    expect(() => db.prepare("UPDATE nodes SET end_kind = 'merged', end_tx = 9, merged_into = ? WHERE node_id = ?").run(a, t)).not.toThrow();
  });

  it("CHECK (end_kind IS NULL) = (end_tx IS NULL): a kind without a tx, and a tx without a kind, both fail", () => {
    const { db, a } = seeded();
    const t = nid("t");
    insert(db, t, a);
    expect(() => db.prepare("UPDATE nodes SET end_kind = 'deleted' WHERE node_id = ?").run(t)).toThrow(/CHECK constraint failed/);
    expect(() => db.prepare("UPDATE nodes SET end_tx = 9 WHERE node_id = ?").run(t)).toThrow(/CHECK constraint failed/);
    expect(() => db.prepare("UPDATE nodes SET end_kind = 'deleted', end_tx = 9 WHERE node_id = ?").run(t)).not.toThrow();
  });

  it("FKs: a parent_id or merged_into that names no node is rejected", () => {
    const { db, a } = seeded();
    expect(() => insert(db, nid("orphan"), nid("ghost"))).toThrow(/FOREIGN KEY constraint failed/);
    const t = nid("t");
    insert(db, t, a);
    expect(() => db.prepare("UPDATE nodes SET end_kind = 'merged', end_tx = 9, merged_into = ? WHERE node_id = ?").run(nid("ghost"), t)).toThrow(/FOREIGN KEY constraint failed/);
  });

  it("born_kind and node_id shape are enforced: 'bogus' and a malformed id are rejected", () => {
    const { db, a } = seeded();
    expect(() => insert(db, nid("x"), a, "bogus")).toThrow(/CHECK constraint failed/);
    expect(() => insert(db, "n_short", a)).toThrow(/CHECK constraint failed/);
  });

  it("a parent row inserted AFTER its child is rejected, which is why the ledger emits parents first", () => {
    const db = freshDb();
    expect(() => insert(db, nid("child"), nid("parent"))).toThrow(/FOREIGN KEY constraint failed/);
    const ledger = new NodeLedger();
    const { inserts } = ledger.step(
      [
        { node_id: nid("child"), born_kind: "split", parent_id: nid("parent"), end_kind: null, merged_into: null },
        { node_id: nid("parent"), born_kind: "init", parent_id: null, end_kind: null, merged_into: null },
      ],
      1,
    );
    expect(inserts.map((r: LedgerRow) => r.node_id)).toEqual([nid("parent"), nid("child")]);
  });
});
