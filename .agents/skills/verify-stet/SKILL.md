---
name: verify-stet
description: >-
  Adversarial end-to-end verification for Stet (`stet-ipc`, `stet-vault`, `stet-code`, `stet-mcp`,
  `stet-cli`, `@stet/trace`, `@stet/ui-shared`, 6 modular `plugins/dsh-*`, and `stet-core/v1` wire
  conformance). Use before committing or shipping changes in the `stet` repository (skip for
  docs-only typo fixes).
---

# Verify `stet`

Run this skill from the `stet` repository root whenever Rust crates, TypeScript packages, DSH plugins, Python crawlers, wire protocol schemas, or MCP tools change. Do not rely on unit tests alone: verify cross-language cryptographic conformance, security/privacy leak guards, and adversarial edge cases.

## Steps

1. **Run the multi-gate adversarial verification script**:
   Execute [verify_stet.py](./scripts/verify_stet.py):
   ```bash
   python3 .agents/skills/verify-stet/scripts/verify_stet.py
   ```
   *(Pass `--quick` during rapid inner-loop edits to run targeted v8 Rust protocol/taste tests instead of the full Cargo workspace, then run without `--quick` before landing.)*

   This enforces 4 gates:
   - **Gate 1 (`stet-core/v1` & `stet-trace/v1` Cross-Language Conformance)**: Runs `node --test contract/verify-stet-core-v1.test.mjs` against `contract/stet-core-v1-vectors.json` (RFC 8785 JCS, BIP-340 Schnorr signatures, NIP-06 root key derivation, Merkle trace proofs, and all 30 Genesis Census v1 content IDs).
   - **Gate 2 (Adversarial JCS, Domain-Separation & Boundary Probes)**: Actively attempts to break canonical serialization and protocol invariants (`NaN`/`Infinity` rejection, `-0` normalization, nested key-order invariance, `undefined` stripping, and domain-tag collision immunity across `node`/`arrow`/`delegation`/`attestation`).
   - **Gate 3 (TypeScript Typecheck, Client Bundles, JS & Python Test Suites)**: Runs `pnpm build` (`tsc --noEmit` + DSH client bundles), `pnpm test` (`vitest run`), modular plugin & script tests (`packages/ui-shared/tests/*.test.mjs`, `plugins/*/tests/*.test.mjs`, `scripts/tests/*.test.mjs`), and Python crawler tests (`tools/crawlers/test_*.py`).
   - **Gate 4 (Security Hygiene & Rust Workspace Tests)**: Scans `crates/`, `packages/`, and `plugins/` against `docs/SECURITY.md` anti-patterns (raw secret logging in `println!`/`eprintln!` or unsanitized `vault_only` leaks) and runs `cargo test --workspace`.

2. **Exercise newly touched surfaces end-to-end**:
   - If you changed `plugins/dsh-*` UI flows, launch or inspect the UI via the `browser` subagent and test interactive edge cases (rapid burst typing, paste detection, mode toggles).
   - If you changed `stet-cli` or `stet-mcp`, invoke the built binary with malformed JSON, missing fields, `vault_only` targets, and unauthorized `bot` role transitions to confirm fail-closed errors.

3. **Report concrete evidence**:
   List the exact commands executed, pass counts and wall time for each gate, and any failures verbatim.
