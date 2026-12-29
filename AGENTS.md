# Stet — Agent & Code-Intelligence Guide

Stet (`/Users/peterwei/wokshop/stet`) is a local-first 3-plane memory and writing instrument (`@stet/trace` L0 browser trace → `stet-vault` L1 SQLCipher store / L2 burst / L3 lineage + Plane 2 isolated project memory + `stet-code` Plane 3 disposable code engine + `stet-mcp` + `stet-cli` → 6 modular DSH plugins under `plugins/dsh-{core,draft,console,focus-monitor,cjk,brand}`). Read `SPEC.md`, `docs/STATUS.md`, `docs/PROTOCOL.md`, `docs/TASTE.md`, and `docs/SECURITY.md` before changing protocol, schema, security boundaries, or authorship rules.

## Verification Before Shipping

Run the `verify-stet` skill (`python3 .agents/skills/verify-stet/scripts/verify_stet.py`, documented in `.agents/skills/verify-stet/SKILL.md`) before committing or shipping changes across `crates/`, `packages/`, `plugins/`, or `contract/`.

## Stet v8.2 Code-Graph & Project Memory Guidance

This worktree is indexed in Stet Plane 3 (`~/.stet/code/`, served over `code.sock`, strictly outside encrypted `vault.db`) and tracked as Plane 2 project `stet` (`thought_field_visible = 0` by default).

Prefer `stet` MCP tools when:
- **"Where is X handled?" / semantic or identifier-split code lookup:**
  Use `code_search` (pass `path: "/Users/peterwei/wokshop/stet"` when running outside this repo).
- **"Where is symbol Y defined?" / callers / callees / blast radius + linked decisions:**
  Use `code_context` (joins Plane 3 definitions/callers/callees + Plane 2 project decisions in one call) or `code_symbol` (`view`: `def` | `refs` | `callers` | `callees` | `blast` | `summary`).
- **"What did we decide previously on `stet`?" / engineering decisions, plans, invariants:**
  Use `get_topic_brief` or `search_field` with `slice_id: "project:stet"` (pass `include_human_prompts: true` when you also want repo-tagged human prompts). Only call `record_project_note` when asked to record a durable decision, invariant, or postmortem.

Use exact grep/ripgrep for known literal strings, regexes, multiline patterns, and file globs. After edits or commits, refresh the worktree index with `code_sync` (MCP) or `/Users/peterwei/.stet/bin/stet code sync /Users/peterwei/wokshop/stet --project stet`.
