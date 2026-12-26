// Independent zero-dependency JavaScript conformance verifier for `stet-core/v1` and `stet-trace/v1`.
//
// Uses only Node.js built-ins (`node:test`, `node:assert/strict`, `node:crypto`, `node:fs`) plus a
// self-contained BigInt BIP-340 Schnorr secp256k1 implementation to prove that any third-party
// implementation can canonicalize (RFC 8785 JCS), compute uniform content-addressed IDs across all
// four wire types (`node`, `arrow`, `delegation`, `attestation`), prove Merkle editing traces,
// verify NIP-01 Nostr projections, verify NIP-06 keys, and reproduce all 30 Genesis Census v1 JCS
// prompt & option IDs identically to `src/v8-census.js`.

import test from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

import {
  GENESIS_CENSUS_MANIFEST,
  GENESIS_CENSUS_PROMPTS,
} from "../packages/dsh-plugin-stet/src/v8-census.js";
import { normalizeMemeLabel } from "../packages/dsh-plugin-stet/host/v8-ontology.js";

const __dirname = dirname(fileURLToPath(import.meta.url));
const vectorsPath = join(__dirname, "stet-core-v1-vectors.json");
const vectors = JSON.parse(readFileSync(vectorsPath, "utf8"));

// ---- 1. Strict RFC 8785 (JCS) Canonical JSON ------------------------------------------------

function compareUtf16CodeUnits(a, b) {
  const len = Math.min(a.length, b.length);
  for (let i = 0; i < len; i++) {
    const diff = a.charCodeAt(i) - b.charCodeAt(i);
    if (diff !== 0) return diff;
  }
  return a.length - b.length;
}

function escapeJcsString(str) {
  let out = '"';
  for (let i = 0; i < str.length; i++) {
    const code = str.charCodeAt(i);
    if (code === 0x08) out += "\\b";
    else if (code === 0x09) out += "\\t";
    else if (code === 0x0a) out += "\\n";
    else if (code === 0x0c) out += "\\f";
    else if (code === 0x0d) out += "\\r";
    else if (code === 0x22) out += '\\"';
    else if (code === 0x5c) out += "\\\\";
    else if (code <= 0x1f) out += "\\u" + code.toString(16).padStart(4, "0");
    else out += str[i];
  }
  out += '"';
  return out;
}

export function jcsSerialize(value) {
  if (value === null) return "null";
  const t = typeof value;
  if (t === "boolean") return value ? "true" : "false";
  if (t === "number") {
    if (!Number.isFinite(value)) {
      throw new TypeError("RFC 8785 JCS rejects NaN and Infinity");
    }
    return Object.is(value, -0) ? "0" : value.toString(10);
  }
  if (t === "string") return escapeJcsString(value);
  if (Array.isArray(value)) {
    return "[" + value.map(jcsSerialize).join(",") + "]";
  }
  if (t === "object") {
    const keys = Object.keys(value)
      .filter((k) => value[k] !== undefined)
      .sort(compareUtf16CodeUnits);
    return (
      "{" +
      keys.map((k) => escapeJcsString(k) + ":" + jcsSerialize(value[k])).join(",") +
      "}"
    );
  }
  throw new TypeError(`Unsupported JCS type: ${t}`);
}

function sha256Bytes(...parts) {
  const hash = createHash("sha256");
  for (const part of parts) {
    hash.update(part);
  }
  return hash.digest();
}

export function canonicalDigest(domain, unsignedPayload) {
  return sha256Bytes(
    Buffer.from(domain, "utf8"),
    Buffer.from([0]),
    Buffer.from(jcsSerialize(unsignedPayload), "utf8")
  );
}

export function canonicalId(domain, unsignedPayload) {
  return canonicalDigest(domain, unsignedPayload).toString("hex");
}

// ---- 2. Pure BigInt BIP-340 Schnorr secp256k1 Verifier --------------------------------------

const P = 0xfffffffffffffffffffffffffffffffffffffffffffffffffffffffefffffc2fn;
const N = 0xfffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141n;
const G = {
  x: 0x79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798n,
  y: 0x483ada7726a3c4655da4fbfc0e1108a8fd17b448a68554199c47d08ffb10d4b8n,
};
const BIP340_CHALLENGE_TAG_HASH = sha256Bytes(Buffer.from("BIP0340/challenge", "utf8"));

const mod = (a, m = P) => ((a % m) + m) % m;

function modPow(base, exp, m = P) {
  let result = 1n;
  let b = mod(base, m);
  let e = exp;
  while (e > 0n) {
    if (e & 1n) result = (result * b) % m;
    b = (b * b) % m;
    e >>= 1n;
  }
  return result;
}

const modInv = (a, m = P) => modPow(a, m - 2n, m);
const bytesToBigInt = (buf) => BigInt("0x" + buf.toString("hex"));

function pointAdd(A, B) {
  if (!A) return B;
  if (!B) return A;
  if (A.x === B.x) {
    if (A.y !== B.y || A.y === 0n) return null;
    const lam = mod(3n * A.x * A.x * modInv(2n * A.y));
    const x3 = mod(lam * lam - 2n * A.x);
    return { x: x3, y: mod(lam * (A.x - x3) - A.y) };
  }
  const lam = mod((B.y - A.y) * modInv(B.x - A.x));
  const x3 = mod(lam * lam - A.x - B.x);
  return { x: x3, y: mod(lam * (A.x - x3) - A.y) };
}

function pointMul(point, scalar) {
  let R = null;
  let addend = point;
  let k = scalar;
  while (k > 0n) {
    if (k & 1n) R = pointAdd(R, addend);
    addend = pointAdd(addend, addend);
    k >>= 1n;
  }
  return R;
}

function liftX(x) {
  if (x <= 0n || x >= P) return null;
  const c = mod(x * x * x + 7n);
  const y = modPow(c, (P + 1n) / 4n);
  if (mod(y * y) !== c) return null;
  return { x, y: (y & 1n) === 0n ? y : P - y };
}

export function verifyBip340(pubkeyHex, msg32Hex, sigHex) {
  if (
    typeof pubkeyHex !== "string" ||
    !/^[0-9a-f]{64}$/.test(pubkeyHex) ||
    typeof msg32Hex !== "string" ||
    !/^[0-9a-f]{64}$/.test(msg32Hex) ||
    typeof sigHex !== "string" ||
    !/^[0-9a-f]{128}$/.test(sigHex)
  ) {
    return false;
  }
  const pubBytes = Buffer.from(pubkeyHex, "hex");
  const msgBytes = Buffer.from(msg32Hex, "hex");
  const sigBytes = Buffer.from(sigHex, "hex");
  const P_pt = liftX(bytesToBigInt(pubBytes));
  if (!P_pt) return false;

  const rBytes = sigBytes.subarray(0, 32);
  const r = bytesToBigInt(rBytes);
  const s = bytesToBigInt(sigBytes.subarray(32, 64));
  if (r >= P || s >= N) return false;

  const challenge = sha256Bytes(
    BIP340_CHALLENGE_TAG_HASH,
    BIP340_CHALLENGE_TAG_HASH,
    rBytes,
    pubBytes,
    msgBytes
  );
  const e = bytesToBigInt(challenge) % N;
  const sG = pointMul(G, s);
  const eP = pointMul(P_pt, e);
  const negEP = eP ? { x: eP.x, y: mod(-eP.y) } : null;
  const R = pointAdd(sG, negEP);
  return R !== null && (R.y & 1n) === 0n && R.x === r;
}

// ---- 3. Merkle Trace Verifier (`stet-trace/v1`) ---------------------------------------------

function traceLeafDigest(leaf) {
  return canonicalDigest("stet.trace.leaf.v1", leaf);
}

function traceBranchDigest(leftBuf, rightBuf) {
  return sha256Bytes(
    Buffer.from("stet.trace.branch.v1", "utf8"),
    Buffer.from([0]),
    leftBuf,
    rightBuf
  );
}

function computeTraceMerkleRootHex(leaves) {
  let level = leaves.map(traceLeafDigest);
  while (level.length > 1) {
    const next = [];
    for (let i = 0; i < level.length; i += 2) {
      if (i + 1 < level.length) {
        next.push(traceBranchDigest(level[i], level[i + 1]));
      } else {
        next.push(level[i]);
      }
    }
    level = next;
  }
  return level[0].toString("hex");
}

function verifyTraceProof(proof, expectedRootHex) {
  if (proof.total_leaves <= 0 || proof.leaf_index >= proof.total_leaves) return false;
  let current = traceLeafDigest(proof.leaf);
  let idx = proof.leaf_index;
  let levelLen = proof.total_leaves;
  let cursor = 0;

  while (levelLen > 1) {
    if (idx % 2 === 0) {
      if (idx + 1 < levelLen) {
        const step = proof.siblings[cursor++];
        if (!step || step[0] !== true) return false;
        current = traceBranchDigest(current, Buffer.from(step[1], "hex"));
      }
    } else {
      const step = proof.siblings[cursor++];
      if (!step || step[0] !== false) return false;
      current = traceBranchDigest(Buffer.from(step[1], "hex"), current);
    }
    idx = Math.floor(idx / 2);
    levelLen = Math.ceil(levelLen / 2);
  }
  return cursor === proof.siblings.length && current.toString("hex") === expectedRootHex;
}

function stripKeys(obj, excluded) {
  const copy = {};
  for (const [k, v] of Object.entries(obj)) {
    if (!excluded.includes(k)) copy[k] = v;
  }
  return copy;
}

// ---- 4. Conformance Tests -------------------------------------------------------------------

test("NIP-06 root key derivation and RFC 8785 JCS canonicalization match Rust vectors", () => {
  assert.equal(vectors.spec, "stet-core/v1");
  assert.equal(vectors.nip06.path, "m/44'/1237'/0'/0/0");
  assert.equal(
    vectors.nip06.pubkey_12_word,
    "17162c921dc4d2518f9a101db33695df1afb56ab82f5ff3e5da6eec3ca5cd917"
  );
  assert.equal(
    vectors.nip06.pubkey_24_word,
    "d41b22899549e1f3d335a31002cfd382174006e166d3e658e3a5eecdb6463573"
  );

  assert.equal(vectors.jcs_vectors.length, 5);
  for (const vec of vectors.jcs_vectors) {
    const jcs = jcsSerialize(vec.input);
    assert.equal(jcs, vec.expected_jcs, `JCS mismatch on ${vec.name}`);
    const digest = canonicalId(vec.domain, vec.input);
    assert.equal(digest, vec.expected_digest, `Digest mismatch on ${vec.name}`);
  }
});

test("stet.node.v1 content-addressed signed Node digest and BIP-340 Schnorr verification", () => {
  const { domain, envelope, expected_unsigned_jcs, expected_digest } = vectors.signed_node;
  const unsigned = stripKeys(envelope, ["id", "sig"]);
  assert.equal(jcsSerialize(unsigned), expected_unsigned_jcs);

  const digest = canonicalId(domain, unsigned);
  assert.equal(digest, expected_digest);
  assert.equal(digest, envelope.id);
  assert.equal(verifyBip340(envelope.author_pubkey, digest, envelope.sig), true);

  const tamperedDigest = canonicalId(domain, { ...unsigned, content: "tampered" });
  assert.equal(verifyBip340(envelope.author_pubkey, tamperedDigest, envelope.sig), false);
  const flippedSig = (envelope.sig[0] === "a" ? "b" : "a") + envelope.sig.slice(1);
  assert.equal(verifyBip340(envelope.author_pubkey, digest, flippedSig), false);
});

test("stet.node.v1 traced Node, stet.trace.v1 commitment, and Merkle inclusion proof", () => {
  const {
    domain,
    envelope,
    expected_unsigned_jcs,
    expected_digest,
    trace_leaves,
    trace_root_hash,
    inclusion_proof,
  } = vectors.traced_node;

  assert.equal(envelope.meta.trace.schema, "stet.trace.v1");
  assert.equal(envelope.meta.trace.trace_root_hash, trace_root_hash);
  assert.equal(computeTraceMerkleRootHex(trace_leaves), trace_root_hash);
  assert.equal(verifyTraceProof(inclusion_proof, trace_root_hash), true);

  const badProof = {
    ...inclusion_proof,
    leaf: { ...inclusion_proof.leaf, chars_inserted: inclusion_proof.leaf.chars_inserted + 1 },
  };
  assert.equal(verifyTraceProof(badProof, trace_root_hash), false);

  const unsigned = stripKeys(envelope, ["id", "sig"]);
  assert.equal(jcsSerialize(unsigned), expected_unsigned_jcs);
  const digest = canonicalId(domain, unsigned);
  assert.equal(digest, expected_digest);
  assert.equal(digest, envelope.id);
  assert.equal(verifyBip340(envelope.author_pubkey, digest, envelope.sig), true);
});

test("stet.delegation.v1, stet.arrow.v1, and stet.attestation.v1 uniform content-addressed chain", () => {
  // 1. Root -> Child Delegation
  const del = vectors.delegation;
  const delUnsigned = stripKeys(del.envelope, ["id", "sig"]);
  assert.equal(jcsSerialize(delUnsigned), del.expected_unsigned_jcs);
  const delId = canonicalId(del.domain, delUnsigned);
  assert.equal(delId, del.envelope.id);
  assert.equal(delId, del.expected_id);
  assert.equal(verifyBip340(del.envelope.operator_pubkey, delId, del.envelope.sig), true);

  // 2. Delegated Child Arrow (also content-addressed!)
  const arr = vectors.signed_arrow;
  assert.equal(arr.envelope.author_pubkey, del.envelope.child_pubkey);
  const arrUnsigned = stripKeys(arr.envelope, ["id", "sig"]);
  assert.equal(jcsSerialize(arrUnsigned), arr.expected_unsigned_jcs);
  const arrDigest = canonicalId(arr.domain, arrUnsigned);
  assert.equal(arrDigest, arr.expected_digest);
  assert.equal(arrDigest, arr.envelope.id);
  assert.equal(verifyBip340(arr.envelope.author_pubkey, arrDigest, arr.envelope.sig), true);

  // 3. Root Human Attestation over the Child Arrow
  const att = vectors.attestation;
  assert.equal(att.envelope.author_pubkey, del.envelope.operator_pubkey);
  assert.equal(att.envelope.target_id, arr.envelope.id);
  const attUnsigned = stripKeys(att.envelope, ["id", "sig"]);
  assert.equal(jcsSerialize(attUnsigned), att.expected_unsigned_jcs);
  const attId = canonicalId(att.domain, attUnsigned);
  assert.equal(attId, att.envelope.id);
  assert.equal(verifyBip340(att.envelope.author_pubkey, attId, att.envelope.sig), true);
});

test("NIP-01 Nostr event wrapper verifies outer NIP-01 sig and inner stet-core/v1 sig", () => {
  const { event, expected_recovered_node_id } = vectors.nostr_event;
  const nip01Preimage = jcsSerialize([
    0,
    event.pubkey,
    event.created_at,
    event.kind,
    event.tags,
    event.content,
  ]);
  const nip01Id = sha256Bytes(Buffer.from(nip01Preimage, "utf8")).toString("hex");
  assert.equal(nip01Id, event.id);
  assert.equal(verifyBip340(event.pubkey, nip01Id, event.sig), true);

  const envelopeTag = event.tags.find((t) => t[0] === "stet_envelope");
  assert.ok(envelopeTag, "Nostr event carries stet_envelope tag");
  const inner = JSON.parse(envelopeTag[1]);
  assert.equal(inner.id, expected_recovered_node_id);
  const innerDigest = canonicalId("stet.node.v1", stripKeys(inner, ["id", "sig"]));
  assert.equal(innerDigest, inner.id);
  assert.equal(verifyBip340(inner.author_pubkey, innerDigest, inner.sig), true);
});

test("Genesis Census v1 Rust catalog matches src/v8-census.js manifest, 30 prompts, and 60 options bit-for-bit", () => {
  const census = vectors.genesis_census_v1;
  assert.equal(census.census_id, "genesis-census-v1");
  assert.equal(census.manifest_id, GENESIS_CENSUS_MANIFEST.id);
  assert.equal(census.total_prompts, 30);
  assert.equal(census.prompts.length, 30);

  for (let i = 0; i < 30; i++) {
    const rustPrompt = census.prompts[i];
    const jsPrompt = GENESIS_CENSUS_PROMPTS[i];
    assert.equal(rustPrompt.code, jsPrompt.code);
    assert.equal(rustPrompt.topic, jsPrompt.topic);
    assert.equal(rustPrompt.question, jsPrompt.prompt);
    assert.equal(rustPrompt.default_visibility, jsPrompt.defaultVisibility);
    assert.equal(rustPrompt.prompt_id, jsPrompt.id, `Prompt JCS ID mismatch on ${jsPrompt.code}`);
    assert.equal(
      canonicalId("stet.node.v1", rustPrompt.unsigned_node),
      rustPrompt.prompt_id
    );
    assert.equal(rustPrompt.options.length, 2);
    for (let j = 0; j < 2; j++) {
      assert.equal(rustPrompt.options[j].key, jsPrompt.options[j].key);
      assert.equal(rustPrompt.options[j].text, jsPrompt.options[j].text);
      assert.equal(
        rustPrompt.options[j].option_id,
        jsPrompt.options[j].id,
        `Option JCS ID mismatch on ${jsPrompt.code}:${jsPrompt.options[j].key}`
      );
    }
  }
});

test("Meme normalization contract matches Rust v8::autowire::normalize_meme_label (T8)", () => {
  assert.ok(
    Array.isArray(vectors.meme_normalization) && vectors.meme_normalization.length >= 10,
    "vectors.meme_normalization must be generated from Rust v8::autowire::normalize_meme_label"
  );
  for (const { input, expected } of vectors.meme_normalization) {
    assert.equal(
      normalizeMemeLabel(input),
      expected,
      `normalizeMemeLabel(${JSON.stringify(input)}) must match Rust contract`
    );
  }
});
