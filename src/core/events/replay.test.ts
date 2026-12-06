// @vitest-environment node
// Pure Automerge replay log & golden L2 contract fixture tests.
import * as A from "@automerge/automerge/slim";
import { beforeAll, describe, expect, it } from "vitest";
import { ensureReady } from "../../automerge/init";
import { DOC_ID, HUMAN_A } from "../../automerge/testkit";
import { initDoc } from "../schema/doc";
import { recordedPeer, seededMint } from "../../editor/testkit";
import type { BurstCloseReason, BurstDto } from "../../storage/port";
import { appendReplayStep, buildReplayLog, emptyReplayLog, replayDocAtTx } from "./replay";

let goldenJson = "";

beforeAll(async () => {
  await ensureReady();
  const fs = await import(/* @vite-ignore */ "node:fs");
  goldenJson = fs.readFileSync("contract/fixtures/l2_session.json", "utf8");
});

describe("replayLog and replayDocAtTx", () => {
  it("reconstructs exact intermediate texts from Automerge change bytes alone and matches incremental appendReplayStep", () => {
    const mint = seededMint(707);
    const genesisDoc = initDoc(DOC_ID, { author: HUMAN_A });
    const genesisBytes = A.getLastLocalChange(genesisDoc)!;

    let incrementalLog = appendReplayStep(emptyReplayLog(), genesisBytes, []);

    const ref = { doc: genesisDoc };
    const { peer, log } = recordedPeer(ref, { mint }, HUMAN_A);

    peer.port.dispatch({ changes: { from: 0, insert: "First sentence." } });
    peer.port.dispatch({ changes: { from: peer.port.text.length, insert: " Second sentence." } });
    peer.port.dispatch({ changes: { from: peer.port.text.indexOf("Second"), insert: "\n\n" } });
    peer.port.dispatch({ changes: { from: peer.port.text.length, insert: " Third sentence after split." } });

    const expectedBodiesByTx: string[] = [];
    for (const step of log) {
      incrementalLog = appendReplayStep(incrementalLog, step.desc.bytes, step.batch.rows);
      for (const _r of step.batch.rows) expectedBodiesByTx.push(step.c.after.body);
    }

    const allChanges = [genesisBytes, ...log.map((s) => s.desc.bytes)];
    const rebuiltLog = buildReplayLog(null, allChanges, HUMAN_A);

    expect(rebuiltLog.points).toEqual(incrementalLog.points);
    expect(rebuiltLog.points.map((p) => p.txId)).toEqual([1, 2, 3, 4]);

    for (let tx = 1; tx <= 4; tx++) {
      const replayed = replayDocAtTx(rebuiltLog, tx);
      expect(replayed.body).toBe(expectedBodiesByTx[tx - 1]);
    }
    // Live frontier doc is completely untouched by replaying earlier transactions.
    expect(peer.ref.doc.body).toBe(expectedBodiesByTx[3]);

    peer.session.detach();
  });

  it("validates contract/fixtures/l2_session.json burst shapes against BurstDto", () => {
    const parsed = JSON.parse(goldenJson) as {
      doc_id: string;
      expected_bursts: Array<{
        node_id: string;
        tx_first: number;
        tx_last: number;
        t_start_ms: number;
        t_end_ms: number;
        close_reason: BurstCloseReason;
        chars_ins: number;
        chars_del: number;
        del_ins_ratio: number | null;
        rewrite_count: number;
        stall_ms: number;
        high_friction: boolean;
        config_json: string;
      }>;
    };

    expect(parsed.expected_bursts).toHaveLength(4);
    const validReasons = new Set<BurstCloseReason>(["pause", "node_jump", "enter", "paste", "big_delete", "ai_resolution"]);

    const dtos: BurstDto[] = parsed.expected_bursts.map((b, i) => ({
      burstId: i + 1,
      docId: parsed.doc_id,
      nodeId: b.node_id,
      txFirst: b.tx_first,
      txLast: b.tx_last,
      tStartMs: b.t_start_ms,
      tEndMs: b.t_end_ms,
      closeReason: b.close_reason,
      charsIns: b.chars_ins,
      charsDel: b.chars_del,
      delInsRatio: b.del_ins_ratio,
      rewriteCount: b.rewrite_count,
      stallMs: b.stall_ms,
      highFriction: b.high_friction,
      configJson: b.config_json,
    }));

    for (const dto of dtos) {
      expect(validReasons.has(dto.closeReason)).toBe(true);
      expect(dto.txLast).toBeGreaterThanOrEqual(dto.txFirst);
      expect(typeof JSON.parse(dto.configJson).pause_ms).toBe("number");
    }
    expect(dtos.filter((d) => d.highFriction)).toHaveLength(1);
    expect(dtos[2]!.closeReason).toBe("big_delete");
  });
});
