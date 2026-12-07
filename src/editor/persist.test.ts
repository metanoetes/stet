// Persistence glue tests (`src/editor/persist.ts`): synchronous enqueue order, no optimistic state, error reporting.
import * as A from "@automerge/automerge/slim";
import { beforeAll, describe, expect, it } from "vitest";
import { INITIAL_STORAGE_STATE, reduceStorage, statusLabel } from "../app/status";
import type { StorageEvent } from "../app/status";
import { ensureReady } from "../automerge/init";
import { DOC_ID, HUMAN_A } from "../automerge/testkit";
import { initDoc } from "../core/schema/doc";
import type { StetDoc } from "../core/schema/doc";
import { StorageError } from "../storage/port";
import type { ChangeMeta, EventsBatch, Storage, WriteAck } from "../storage/port";
import { lineageMethodsOf, marginMethodsOf, memoryStorage, settingsMethodsOf } from "../storage/memory";
import { createTauriStorage } from "../storage/tauri";
import type { InvokeFn } from "../storage/tauri";
import { persistChange } from "./persist";
import { headlessPeer, seededMint } from "./testkit";

beforeAll(ensureReady);

const flushMicrotasks = async () => {
  for (let i = 0; i < 8; i++) await Promise.resolve();
};

describe("persistChange", () => {
  it("enqueues appendChanges BEFORE appendEvents synchronously and updates status only after ack resolves", async () => {
    const order: string[] = [];
    const resolvers: Array<() => void> = [];
    const fakeInvoke: InvokeFn = (async (cmd: string) => {
      order.push(`invoke:${cmd}`);
      await new Promise<void>((r) => resolvers.push(r));
      return { commitSeq: order.length };
    }) as InvokeFn;
    const storage = createTauriStorage(fakeInvoke);

    // Spy on the port methods themselves to prove synchronous call order inside the editing turn.
    const syncCalls: string[] = [];
    const wrapped: Storage = {
      ...storage,
      appendChanges(bytes: Uint8Array, meta: ChangeMeta): Promise<WriteAck> {
        syncCalls.push("appendChanges");
        return storage.appendChanges(bytes, meta);
      },
      appendEvents(batch: EventsBatch): Promise<WriteAck> {
        syncCalls.push("appendEvents");
        return storage.appendEvents(batch);
      },
    };

    const events: StorageEvent[] = [];
    let badgeState = INITIAL_STORAGE_STATE;
    const ref = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    const peer = headlessPeer(ref, { mint: seededMint(505) }, (c) => {
      persistChange(c, {
        storage: wrapped,
        actorPubkey: HUMAN_A,
        now: () => 12_345,
        onEvent: (e) => {
          events.push(e);
          badgeState = reduceStorage(badgeState, e);
        },
      });
    });

    peer.port.dispatch({ changes: { from: 0, insert: "Hello durable world" } });

    // Right after the keystroke, BOTH writes were handed to the port in order, and the badge is STILL "In memory" (no optimistic save).
    expect(syncCalls).toEqual(["appendChanges", "appendEvents"]);
    expect(events).toEqual([]);
    expect(statusLabel(badgeState)).toBe("In memory");

    // Resolve `append_change`, then `append_events`.
    await flushMicrotasks();
    resolvers.shift()!();
    await flushMicrotasks();
    expect(statusLabel(badgeState)).toBe("Saved to this device");

    resolvers.shift()!();
    await flushMicrotasks();
    expect(events).toHaveLength(2);
    expect(badgeState).toEqual({ kind: "durable", commitSeq: 2 });

    peer.session.detach();
  });

  it("moves the badge to quarantined on a write failure and still sends bytes if derivation fails", async () => {
    let appendedBytes = 0;
    const failingStorage: Storage = {
      ...settingsMethodsOf(memoryStorage),
      ...lineageMethodsOf(memoryStorage),
      ...marginMethodsOf(memoryStorage),
      appendChanges: async () => {
        appendedBytes += 1;
        throw new StorageError("write_failed", "disk full");
      },
      appendEvents: async () => ({ kind: "memory" }),
      loadDoc: async () => ({ snapshot: null, changes: [] }),
      l2Bursts: async () => [],
      ready: async () => true,
      openFailure: () => null,
      identity: async () => null,
    };

    let state = INITIAL_STORAGE_STATE;
    const ref = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    const peer = headlessPeer(ref, { mint: seededMint(606) }, (c) => {
      persistChange(c, {
        storage: failingStorage,
        actorPubkey: "BAD_PUBKEY", // makes deriveEvents throw AFTER appendChanges was called
        now: () => 1,
        onEvent: (e) => {
          state = reduceStorage(state, e);
        },
      });
    });

    peer.port.dispatch({ changes: { from: 0, insert: "still sent bytes" } });
    expect(appendedBytes).toBe(1);
    expect(state).toEqual({ kind: "quarantined" });
    expect(statusLabel(state)).toBe("Not saving: a write failed");

    peer.session.detach();
  });

  it("persists a fresh document's genesis change cleanly without quarantining on an uninitialised before-doc", async () => {
    const calls: string[] = [];
    const storage = createTauriStorage((async (cmd: string) => {
      calls.push(cmd);
      return { commitSeq: calls.length };
    }) as InvokeFn);

    let state = INITIAL_STORAGE_STATE;
    const before = A.init<StetDoc>({ author: HUMAN_A });
    const after = initDoc(DOC_ID, { author: HUMAN_A });
    persistChange(
      { before, after, patches: [], tr: null },
      {
        storage,
        actorPubkey: HUMAN_A,
        now: () => 1_000,
        onEvent: (e) => {
          state = reduceStorage(state, e);
        },
      },
    );
    await flushMicrotasks();
    // Genesis has no L1 rows or births/ends, so only `append_change` runs, and badge moves cleanly to durable.
    expect(calls).toEqual(["append_change"]);
    expect(state).toEqual({ kind: "durable", commitSeq: 1 });
    expect(statusLabel(state)).toBe("Saved to this device");
  });
});
