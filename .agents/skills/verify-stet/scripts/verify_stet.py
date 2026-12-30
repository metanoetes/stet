#!/usr/bin/env python3
"""4-Gate adversarial verification suite for the Stet repository."""

from __future__ import annotations

import argparse
import glob
import re
import subprocess
import sys
import time
from pathlib import Path

STET_ROOT = Path(__file__).resolve().parents[4]

SECRET_LOG_RE = re.compile(
    r"\b(?:println!|eprintln!|dbg!|console\.log)\s*\([^)]*\b(?:mnemonic|seed_phrase|root_secret_key|sqlcipher_key|passphrase)\b",
    re.IGNORECASE,
)


def run_step(label: str, cmd: list[str], cwd: Path = STET_ROOT) -> float:
    t0 = time.monotonic()
    print(f"\n==> [{label}] {' '.join(cmd)}", flush=True)
    proc = subprocess.run(cmd, cwd=str(cwd))
    dt = time.monotonic() - t0
    if proc.returncode != 0:
        print(f"FAIL [{label}] exited with code {proc.returncode} ({dt:.2f}s)", file=sys.stderr)
        raise SystemExit(proc.returncode)
    print(f"PASS [{label}] ({dt:.2f}s)", flush=True)
    return dt


def gate2_adversarial_jcs_probes() -> float:
    t0 = time.monotonic()
    print("\n==> [Gate 2: Adversarial JCS & Domain-Separation Probes]", flush=True)
    probe_js = r"""
import assert from "node:assert/strict";
import { jcsSerialize, canonicalDigest } from "./contract/verify-stet-core-v1.test.mjs";

// 1. Reject NaN / Infinity per RFC 8785
for (const bad of [NaN, Infinity, -Infinity]) {
  assert.throws(() => jcsSerialize({ x: bad }), /RFC 8785 JCS rejects/);
}

// 2. Normalize -0 -> "0" and strip undefined keys deterministically
assert.equal(jcsSerialize({ b: -0, a: undefined, c: [1, -0] }), '{"b":0,"c":[1,0]}');

// 3. Key-order invariance across nested objects & UTF-16 sorting
const objA = { z: 1, a: { d: "x", "\u00e9": 2, "\u0065\u0301": 3 }, m: true };
const objB = { m: true, a: { "\u0065\u0301": 3, d: "x", "\u00e9": 2 }, z: 1 };
assert.equal(jcsSerialize(objA), jcsSerialize(objB));

// 4. Domain-tag collision immunity on identical payloads
const payload = { v: 1, author_pubkey: "0".repeat(64), created_at: 1766435000000 };
const dNode = canonicalDigest("stet.node.v1", payload).toString("hex");
const dArrow = canonicalDigest("stet.arrow.v1", payload).toString("hex");
const dDeleg = canonicalDigest("stet.delegation.v1", payload).toString("hex");
const dAttest = canonicalDigest("stet.attestation.v1", payload).toString("hex");
assert.equal(new Set([dNode, dArrow, dDeleg, dAttest]).size, 4, "Domain tags must never collide");

console.log("Adversarial JCS & domain-tag probes: 4/4 invariants held.");
"""
    proc = subprocess.run(["node", "--input-type=module", "-e", probe_js], cwd=str(STET_ROOT))
    dt = time.monotonic() - t0
    if proc.returncode != 0:
        raise SystemExit(proc.returncode)
    print(f"PASS [Gate 2: Adversarial JCS & Domain-Separation Probes] ({dt:.2f}s)", flush=True)
    return dt


def gate4_security_static_scan() -> None:
    print("\n==> [Gate 4a: SECURITY.md Secret-Logging Hygiene Scan]", flush=True)
    hits: list[str] = []
    for root_dir in (STET_ROOT / "crates", STET_ROOT / "packages", STET_ROOT / "plugins"):
        if not root_dir.exists():
            continue
        for path in root_dir.rglob("*"):
            if not path.is_file() or path.suffix not in {".rs", ".ts", ".js", ".mjs"}:
                continue
            if "tests" in path.parts or path.name.endswith((".test.mjs", ".test.ts")):
                continue
            text = path.read_text(encoding="utf-8", errors="ignore")
            for idx, line in enumerate(text.splitlines(), start=1):
                if SECRET_LOG_RE.search(line):
                    hits.append(f"{path.relative_to(STET_ROOT)}:{idx}: {line.strip()}")
    if hits:
        print("FAIL [SECURITY.md] Potential secret/key material logged:", file=sys.stderr)
        for h in hits:
            print(f"  {h}", file=sys.stderr)
        raise SystemExit(1)
    print("PASS [Gate 4a: Zero secret/key logging matches in non-test Rust/TS sources]", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(description="Adversarial verifier for Stet")
    parser.add_argument("--quick", action="store_true", help="Run targeted v8 Rust protocol/taste tests instead of full workspace")
    args = parser.parse_args()

    t_start = time.monotonic()

    # Gate 1: Cross-language stet-core/v1 & stet-trace/v1 conformance
    run_step("Gate 1: stet-core/v1 Wire Conformance", ["node", "--test", "contract/verify-stet-core-v1.test.mjs"])

    # Gate 2: Adversarial JCS & domain-tag break-it probes
    gate2_adversarial_jcs_probes()

    # Gate 3: TypeScript build + Vitest + modular DSH plugin & script node:test suites
    run_step("Gate 3a: TypeScript & DSH Client Bundle Build", ["pnpm", "build"])
    run_step("Gate 3b: Vitest Suite", ["pnpm", "test"])
    plugin_tests = sorted(
        glob.glob(str(STET_ROOT / "packages/ui-shared/tests/*.test.mjs"))
        + glob.glob(str(STET_ROOT / "plugins/*/tests/*.test.mjs"))
        + glob.glob(str(STET_ROOT / "scripts/tests/*.test.mjs"))
    )
    if plugin_tests:
        rel_tests = [str(Path(p).relative_to(STET_ROOT)) for p in plugin_tests]
        run_step(
            "Gate 3c: Modular DSH Plugin & Script Node Tests",
            ["node", "--test", "--test-force-exit", "--test-timeout=30000", *rel_tests],
        )

    # Gate 3d: Python crawler unit tests
    if (STET_ROOT / "tools/crawlers").exists():
        run_step(
            "Gate 3d: Python Crawler Tests",
            ["python3", "-m", "unittest", "discover", "-s", "tools/crawlers", "-p", "test_*.py"],
        )

    # Gate 4: Security hygiene scan + Rust cargo tests
    gate4_security_static_scan()
    if args.quick:
        run_step(
            "Gate 4b: Rust v8 Protocol & Taste Tests (--quick)",
            [
                "cargo",
                "test",
                "-p",
                "stet-vault",
                "--test",
                "v8_protocol_editions",
                "--test",
                "v8_active_taste_superposition",
            ],
        )
    else:
        run_step("Gate 4b: Cargo Workspace Tests", ["cargo", "test", "--workspace"])

    total_dt = time.monotonic() - t_start
    print(f"\nALL STET VERIFICATION GATES PASSED in {total_dt:.2f}s.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
