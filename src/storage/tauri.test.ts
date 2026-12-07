// @vitest-environment node
// Desktop storage adapter (`tauri.ts`), binary frame codec (`frame.ts`), and host selection (`index.ts`).
import { beforeAll, describe, expect, it } from "vitest";
import { INITIAL_STORAGE_STATE, reduceStorage, statusLabel } from "../app/status";
import { DOC_ID, HUMAN_A } from "../automerge/testkit";
import { decodeDocFrame, encodeDocFrame } from "./frame";
import { detectHost, selectStorage } from "./index";
import { memoryStorage } from "./memory";
import { StorageError } from "./port";
import type { ChangeMeta, EventsBatch } from "./port";
import { createTauriStorage, tauriStorage } from "./tauri";
import type { InvokeFn } from "./tauri";

const AGENT_A = "b".repeat(64);
let goldenHex = "";

function bytesToHex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

function hexToBytes(hex: string): Uint8Array {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  return out;
}

beforeAll(async () => {
  const fs = await import(/* @vite-ignore */ "node:fs");
  goldenHex = fs.readFileSync("contract/fixtures/doc_frame_v1.hex", "utf8").trim();
});

const SAMPLE_META: ChangeMeta = {
  doc_id: DOC_ID,
  hash: "c".repeat(64),
  actor: "22".repeat(16),
  seq: 1,
  author: HUMAN_A,
  am_time_s: 1_700_000_000,
  deps: [],
  ingested_ms: 5_000,
  heads: [],
  texts: [],
};

const SAMPLE_BATCH: EventsBatch = {
  doc_id: DOC_ID,
  rows: [
    {
      kind: "change",
      change_hash: "c".repeat(64),
      ord: 0,
      t_ms: 5_000,
      actor_pubkey: HUMAN_A,
      node_id: "n_aaaaaaaaaaaa",
      op_type: "insert",
      chars_ins: 5,
      chars_del: 0,
      inserted: "hello",
      deleted: "",
    },
  ],
  births: [{ node_id: "n_aaaaaaaaaaaa", born_kind: "init", parent_id: null, born_row: 0 }],
  ends: [],
};

describe("doc_frame_v1 binary framing", () => {
  it("matches the shared Rust/TS golden vector byte-for-byte", () => {
    const enc = new TextEncoder();
    const dec = new TextDecoder();

    const frame = encodeDocFrame(enc.encode("SNAP"), [enc.encode("c1"), enc.encode("c23")]);
    expect(bytesToHex(frame)).toBe(goldenHex);

    const decoded = decodeDocFrame(hexToBytes(goldenHex));
    expect(dec.decode(decoded.snapshot!)).toBe("SNAP");
    expect(decoded.changes.map((c) => dec.decode(c))).toEqual(["c1", "c23"]);
  });

  it("round-trips empty and snapshot-less documents and rejects malformed frames", () => {
    const empty = encodeDocFrame(null, []);
    expect(decodeDocFrame(empty)).toEqual({ snapshot: null, changes: [] });

    expect(() => decodeDocFrame(new Uint8Array([]))).toThrow(/truncated/);
    expect(() => decodeDocFrame(new Uint8Array([2, 0, 0, 0, 0, 0]))).toThrow(/version/);
    expect(() => decodeDocFrame(new Uint8Array([1, 9, 0, 0, 0, 0]))).toThrow(/has_snapshot/);
    expect(() => decodeDocFrame(new Uint8Array([1, 0, 0, 0, 0, 0, 0xff]))).toThrow(/trailing/);
  });
});

describe("detectHost and selectStorage", () => {
  it("selects memoryStorage unless __TAURI_INTERNALS__ is an object", () => {
    expect(detectHost({} as typeof globalThis)).toBe("browser");
    expect(selectStorage({} as typeof globalThis)).toBe(memoryStorage);

    const fakeTauri = { __TAURI_INTERNALS__: {} } as unknown as typeof globalThis;
    expect(detectHost(fakeTauri)).toBe("tauri");
    expect(selectStorage(fakeTauri)).toBe(tauriStorage);
  });
});

describe("TauriStorage", () => {
  it("sends raw Uint8Array bodies, serialises IPC calls in FIFO order, and mints DurableAck only from positive commitSeq", async () => {
    const calls: string[] = [];
    let releaseFirst!: () => void;
    const firstGate = new Promise<void>((r) => {
      releaseFirst = r;
    });

    const fakeInvoke: InvokeFn = (async (cmd, args, options) => {
      calls.push(`start:${cmd}`);
      if (cmd === "append_change") {
        expect(args).toBeInstanceOf(Uint8Array);
        expect(Array.isArray(args)).toBe(false);
        const hdrs = options?.headers as Record<string, string>;
        expect(JSON.parse(hdrs["x-stet-meta"]!)).toEqual(SAMPLE_META);
        await firstGate;
        calls.push(`end:${cmd}`);
        return { commitSeq: 7 };
      }
      if (cmd === "append_events") {
        calls.push(`end:${cmd}`);
        return { commitSeq: 8 };
      }
      if (cmd === "load_doc") {
        const bytes = encodeDocFrame(null, [new Uint8Array([9, 8, 7])]);
        return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
      }
      if (cmd === "identity_status") {
        return { humanPubkey: HUMAN_A, agentPubkey: AGENT_A, defaultDocId: DOC_ID };
      }
      if (cmd === "l2_bursts") {
        expect(args).toEqual({ docId: DOC_ID, fromTx: 1, toTx: 10 });
        return [
          {
            burstId: 1,
            docId: DOC_ID,
            nodeId: "n_aaaaaaaaaaaa",
            txFirst: 1,
            txLast: 3,
            tStartMs: 1_000,
            tEndMs: 1_800,
            closeReason: "enter",
            charsIns: 45,
            charsDel: 25,
            delInsRatio: 25 / 45,
            rewriteCount: 0,
            stallMs: 500,
            highFriction: true,
            configJson: "{}",
          },
        ];
      }
      throw new Error(`unexpected cmd ${cmd}`);
    }) as InvokeFn;

    const s = createTauriStorage(fakeInvoke);
    const p1 = s.appendChanges(new Uint8Array([10, 20]), SAMPLE_META);
    const p2 = s.appendEvents(SAMPLE_BATCH);

    // `append_events` must NOT have started while `append_change` is still in flight.
    await Promise.resolve();
    expect(calls).toEqual(["start:append_change"]);

    releaseFirst();
    const [ack1, ack2] = await Promise.all([p1, p2]);
    expect(calls).toEqual(["start:append_change", "end:append_change", "start:append_events", "end:append_events"]);
    expect(ack1.kind).toBe("durable");
    expect(ack2.kind).toBe("durable");
    if (ack1.kind === "durable" && ack2.kind === "durable") {
      expect(ack1.commitSeq).toBe(7);
      expect(ack2.commitSeq).toBe(8);
    }

    const state = reduceStorage(reduceStorage(INITIAL_STORAGE_STATE, { type: "ack", ack: ack1 }), { type: "ack", ack: ack2 });
    expect(state).toEqual({ kind: "durable", commitSeq: 8 });
    expect(statusLabel(state)).toBe("Saved to this device");

    expect(await s.ready()).toBe(true);
    expect(await s.identity()).toEqual({ humanPubkey: HUMAN_A, agentPubkey: AGENT_A, defaultDocId: DOC_ID });
    const loaded = await s.loadDoc(DOC_ID);
    expect(loaded.snapshot).toBeNull();
    expect(loaded.changes).toEqual([new Uint8Array([9, 8, 7])]);

    const bursts = await s.l2Bursts(DOC_ID, 1, 10);
    expect(bursts).toHaveLength(1);
    expect(bursts[0]!.highFriction).toBe(true);
    expect(bursts[0]!.closeReason).toBe("enter");

    // Memory adapter never re-implements chunking: always answers [].
    expect(await memoryStorage.l2Bursts(DOC_ID, 1, 10)).toEqual([]);
  });

  it("refuses non-positive or malformed commitSeq responses and maps open errors", async () => {
    const badAck = createTauriStorage((async () => ({ commitSeq: 0 })) as InvokeFn);
    await expect(badAck.appendEvents(SAMPLE_BATCH)).rejects.toBeInstanceOf(StorageError);
    await expect(badAck.appendChanges(new Uint8Array([]), SAMPLE_META)).rejects.toThrow(/empty change/);

    const locked = createTauriStorage((async () => {
      throw { code: "undecryptable", message: "bad key" };
    }) as InvokeFn);
    expect(await locked.ready()).toBe(false);
    expect(locked.openFailure()).toBe("undecryptable");
    expect(await locked.identity()).toBeNull();
    // Settings is honest about the same vault: nothing privileged can run.
    expect(await locked.settingsUnavailableReason()).toBe("vault_unavailable");
    await expect(locked.exportRecoveryPhrase()).rejects.toMatchObject({ code: "undecryptable" });
  });
});

describe("TauriStorage Settings (Phase 3)", () => {
  const SLOT = (id: string, over: Record<string, unknown> = {}) => ({
    configId: id,
    kind: "ollama",
    baseUrl: null,
    modelId: "",
    enabled: false,
    updatedMs: 3,
    keyPresent: false,
    ...over,
  });

  it("invokes each Settings command with Rust's argument names and only ever returns shapes that cannot hold a key", async () => {
    const calls: Array<{ cmd: string; args: unknown }> = [];
    const fakeInvoke: InvokeFn = (async (cmd, args) => {
      calls.push({ cmd, args });
      switch (cmd) {
        case "identity_status":
          return { humanPubkey: HUMAN_A, agentPubkey: AGENT_A, defaultDocId: DOC_ID };
        case "model_configs":
          return [SLOT("background", { modelId: "llama3.2:latest", keyPresent: true }), SLOT("agent", { kind: "anthropic" })];
        case "model_set_config":
          return { commitSeq: 9 };
        case "model_set_key":
          return null;
        case "model_key_status":
          // Adversarial: a response carrying more than the contract allows must not be passed on.
          return { present: true, key: "LEAK" };
        case "model_clear_key":
          return null;
        case "model_catalog":
          return [{ name: "llama3.2:latest", sizeBytes: 2_011_739_019, family: "llama", parameterSize: "3.2B" }];
        case "model_test_connection":
          return { ok: false, message: "anthropic answered HTTP 401: invalid x-api-key", replyPreview: null };
        case "export_recovery_phrase":
          return "alpha bravo";
        default:
          throw new Error(`unexpected ${cmd}`);
      }
    }) as InvokeFn;
    const s = createTauriStorage(fakeInvoke);

    expect(await s.settingsUnavailableReason()).toBeNull();
    const configs = await s.modelConfigs();
    expect(configs.map((c) => c.configId)).toEqual(["background", "agent"]);
    expect(configs[0]!.keyPresent).toBe(true);
    expect(JSON.stringify(configs)).not.toContain("LEAK");

    const ack = await s.setModelConfig({ config_id: "background", kind: "ollama", base_url: "http://localhost:11434", model_id: "llama3.2:latest", enabled: true, updated_ms: 1 });
    expect(ack.kind).toBe("durable");
    if (ack.kind === "durable") expect(ack.commitSeq).toBe(9);

    await s.setModelKey("agent", "sk-test-key");
    expect(await s.modelKeyStatus("agent")).toEqual({ present: true });
    await s.clearModelKey("agent");
    expect(await s.modelCatalog(null)).toEqual([{ name: "llama3.2:latest", sizeBytes: 2_011_739_019, family: "llama", parameterSize: "3.2B" }]);
    expect(await s.testModelConnection("agent")).toEqual({ ok: false, message: "anthropic answered HTTP 401: invalid x-api-key", replyPreview: null });
    expect(await s.exportRecoveryPhrase()).toBe("alpha bravo");

    // Rust's parameter names, in camelCase: `cfg`, `req`, `configId`, `baseUrl`.
    expect(calls.find((c) => c.cmd === "model_set_config")!.args).toEqual({
      cfg: { config_id: "background", kind: "ollama", base_url: "http://localhost:11434", model_id: "llama3.2:latest", enabled: true, updated_ms: 1 },
    });
    expect(calls.find((c) => c.cmd === "model_set_key")!.args).toEqual({ req: { config_id: "agent", key: "sk-test-key" } });
    expect(calls.find((c) => c.cmd === "model_key_status")!.args).toEqual({ configId: "agent" });
    expect(calls.find((c) => c.cmd === "model_clear_key")!.args).toEqual({ configId: "agent" });
    expect(calls.find((c) => c.cmd === "model_catalog")!.args).toEqual({ baseUrl: null });
    expect(calls.find((c) => c.cmd === "model_test_connection")!.args).toEqual({ configId: "agent" });
    expect(calls.find((c) => c.cmd === "export_recovery_phrase")!.args).toBeUndefined();
  });

  it("refuses an empty key before any invoke, and maps the `model` code without touching the storage state", async () => {
    let invoked = 0;
    const s = createTauriStorage((async () => {
      invoked += 1;
      throw { code: "model", message: "anthropic answered HTTP 401: invalid x-api-key" };
    }) as InvokeFn);
    await expect(s.setModelKey("agent", "")).rejects.toThrow(/empty API key/);
    expect(invoked).toBe(0);
    const failure = await s.testModelConnection("agent").catch((e: unknown) => e);
    expect(failure).toBeInstanceOf(StorageError);
    expect((failure as StorageError).code).toBe("model");
    expect((failure as StorageError).message).toContain("anthropic answered HTTP 401: invalid x-api-key");
    // A Settings failure is not a storage state: the open-failure slot stays empty.
    expect(s.openFailure()).toBeNull();
    // Malformed answers are contract violations, never acks or statuses.
    await expect(createTauriStorage((async () => ({ commitSeq: 0 })) as InvokeFn).setModelConfig({ config_id: "agent", kind: "ollama", base_url: null, model_id: "m", enabled: false, updated_ms: 1 })).rejects.toBeInstanceOf(StorageError);
    await expect(createTauriStorage((async () => ({ key: "x" })) as InvokeFn).modelKeyStatus("agent")).rejects.toThrow(/present/);
    await expect(createTauriStorage((async () => "") as InvokeFn).exportRecoveryPhrase()).rejects.toThrow(/phrase/);
  });
});

describe("taste profile commands (Phase 3 B2)", () => {
  const profile = {
    traits: [],
    rules: [],
    settings: { docId: DOC_ID, docScope: "global", globalResetAtMs: null, docResetAtMs: null, vaultOnly: false },
    effective: { traits: [], rules: [], negative: [], omitted: 0, omittedIds: [] },
  };

  it("calls each command by name with the Rust parameter names, camelCased", async () => {
    const calls: Array<{ cmd: string; args: unknown }> = [];
    const s = createTauriStorage((async (cmd: string, args?: unknown) => {
      calls.push({ cmd, args });
      return cmd === "taste_profile" ? profile : { changed: true, commitSeq: 12 };
    }) as InvokeFn);

    expect((await s.tasteProfile(DOC_ID)).settings.docScope).toBe("global");
    expect(await s.tasteSetTraitState(DOC_ID, 4, "muted")).toEqual({ changed: true, commitSeq: 12 });
    await s.tasteAddRule(DOC_ID, "document", "no em-dashes", 3);
    await s.tasteRetireRule(9);
    await s.tasteReset("global");
    await s.tasteReset("document", DOC_ID);
    await s.docSetTasteScope(DOC_ID, "excluded");

    const by = (cmd: string) => calls.filter((c) => c.cmd === cmd).map((c) => c.args);
    expect(by("taste_profile")).toEqual([{ docId: DOC_ID }]);
    expect(by("taste_set_trait_state")).toEqual([{ docId: DOC_ID, traitId: 4, state: "muted" }]);
    expect(by("taste_add_rule")).toEqual([{ docId: DOC_ID, scope: "document", text: "no em-dashes", priority: 3 }]);
    expect(by("taste_retire_rule")).toEqual([{ ruleId: 9 }]);
    expect(by("taste_reset")).toEqual([
      { scope: "global", docId: null },
      { scope: "document", docId: DOC_ID },
    ]);
    expect(by("doc_set_taste_scope")).toEqual([{ docId: DOC_ID, scope: "excluded" }]);
  });

  it("never mints a DurableAck from a taste write, and a write that changed nothing carries no commit", async () => {
    const noop = createTauriStorage((async () => ({ changed: false, commitSeq: null })) as InvokeFn);
    expect(await noop.tasteRetireRule(1)).toEqual({ changed: false, commitSeq: null });
    const r = (await createTauriStorage((async () => ({ changed: true, commitSeq: 5 })) as InvokeFn).tasteRetireRule(1)) as unknown as Record<string, unknown>;
    expect(Object.keys(r).sort()).toEqual(["changed", "commitSeq"]);
    expect("kind" in r).toBe(false);
    // `changed` and a commit must agree; anything else is a contract violation.
    for (const bad of [{ changed: true, commitSeq: null }, { changed: false, commitSeq: 3 }, { changed: "yes", commitSeq: 3 }, null, { commitSeq: 3 }]) {
      await expect(createTauriStorage((async () => bad) as InvokeFn).tasteReset("global")).rejects.toBeInstanceOf(StorageError);
    }
    await expect(createTauriStorage((async () => ({ traits: [] })) as InvokeFn).tasteProfile(DOC_ID)).rejects.toThrow(/taste_profile/);
  });

  it("maps the profile's own refusal to `invalid`, not to a failing disk, and leaves the storage state alone", async () => {
    const s = createTauriStorage((async () => {
      throw { code: "invalid", message: "trait 9 belongs to a different scope than this document's profile" };
    }) as InvokeFn);
    const e = (await s.tasteSetTraitState(DOC_ID, 9, "pinned").catch((x: unknown) => x)) as StorageError;
    expect(e).toBeInstanceOf(StorageError);
    expect(e.code).toBe("invalid");
    expect(s.openFailure()).toBeNull();
  });

  it("the browser adapter reads an empty profile and refuses every write", async () => {
    const empty = await memoryStorage.tasteProfile(DOC_ID);
    expect(empty).toMatchObject({ traits: [], rules: [], settings: { docId: DOC_ID, docScope: "global" } });
    await expect(memoryStorage.tasteSetTraitState(DOC_ID, 1, "muted")).rejects.toBeInstanceOf(StorageError);
    await expect(memoryStorage.tasteAddRule(DOC_ID, "global", "x", 0)).rejects.toBeInstanceOf(StorageError);
    await expect(memoryStorage.tasteRetireRule(1)).rejects.toBeInstanceOf(StorageError);
    await expect(memoryStorage.tasteReset("global")).rejects.toBeInstanceOf(StorageError);
    await expect(memoryStorage.docSetTasteScope(DOC_ID, "excluded")).rejects.toBeInstanceOf(StorageError);
  });
});

describe("TauriStorage — a model call is off the write chain", () => {
  it("a keystroke's append_change settles while proposalRequest is still in flight", async () => {
    const calls: string[] = [];
    let release!: () => void;
    const gate = new Promise<void>((r) => {
      release = r;
    });
    const HEADS = ["a".repeat(64)];
    const dto = {
      proposalId: "p_aaaaaaaaaaaa",
      threadId: null,
      docId: DOC_ID,
      nodeId: "n_aaaaaaaaaaaa",
      agentPubkey: AGENT_A,
      baseHeads: HEADS,
      beforeText: "the quick fox",
      proposedText: "the quick brown fox",
      createdMs: 1,
      resolution: null,
      resolvedMs: null,
      finalText: null,
      acceptedChangeHash: null,
      resolvedTx: null,
      supersededBy: null,
      kind: "edit",
      trigger: null,
      rationale: null,
      evidence: null,
    };

    const s = createTauriStorage((async (cmd: string) => {
      calls.push(cmd);
      if (cmd === "proposal_request") {
        await gate;
        return { ...dto };
      }
      if (cmd === "append_change") return { commitSeq: 3 };
      throw new Error(`unexpected invoke: ${cmd}`);
    }) as InvokeFn);

    const pending = s.proposalRequest({
      doc_id: DOC_ID,
      node_id: "n_aaaaaaaaaaaa",
      thread_id: null,
      instruction: "tighten this",
      base_heads: HEADS,
      before_text: "the quick fox",
      context: null,
    });
    await Promise.resolve();
    // The model call has started and has not answered: on the chain, the next expect would hang for its timeout.
    expect(calls).toEqual(["proposal_request"]);
    const ack = await s.appendChanges(new Uint8Array([1]), SAMPLE_META);
    expect(ack.kind).toBe("durable");
    if (ack.kind === "durable") expect(ack.commitSeq).toBe(3);
    expect(calls).toEqual(["proposal_request", "append_change"]);

    release();
    expect((await pending).proposalId).toBe("p_aaaaaaaaaaaa");
  });
});

describe("TauriStorage — the text projection crosses IPC in the change's header", () => {
  it("carries heads and the touched paragraphs as x-stet-meta, never in the body", async () => {
    let seen: ChangeMeta | null = null;
    let body: unknown = null;
    const s = createTauriStorage((async (_cmd: string, args?: unknown, options?: { headers?: Record<string, string> }) => {
      body = args;
      const hdrs = options?.headers as Record<string, string>;
      seen = JSON.parse(hdrs["x-stet-meta"]!) as ChangeMeta;
      return { commitSeq: 1 };
    }) as InvokeFn);

    const meta: ChangeMeta = {
      ...SAMPLE_META,
      heads: ["a".repeat(64)],
      texts: [{ nodeId: "n_aaaaaaaaaaaa", text: "the quick brown fox", attribution: { human_chars: 19, ai_chars: 0, modified_chars: 0 } }],
    };
    await s.appendChanges(new Uint8Array([1, 2]), meta);

    expect(body).toBeInstanceOf(Uint8Array);
    expect(seen!.heads).toEqual(["a".repeat(64)]);
    expect(seen!.texts).toEqual([
      { nodeId: "n_aaaaaaaaaaaa", text: "the quick brown fox", attribution: { human_chars: 19, ai_chars: 0, modified_chars: 0 } },
    ]);
    // The bytes stay the raw body: the text never inflates it, so the change remains the primary record.
    expect((body as Uint8Array).length).toBe(2);
  });
});
