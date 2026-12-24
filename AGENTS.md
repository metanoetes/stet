# Stet — Agent & GBrain Guide

Stet (`/Users/peterwei/wokshop/stet`) is a local-first writing instrument (`@stet/trace` L0 browser trace → `stet-vault` L1 SQLCipher store / L2 burst / L3 lineage + `stet-mcp` + `stet-cli` → `@stet/dsh-plugin-stet` sole GUI head). Read `SPEC.md`, `docs/STATUS.md`, `docs/PROTOCOL.md`, `docs/TASTE.md`, and `docs/SECURITY.md` before changing protocol, schema, security boundaries, or authorship rules.

## Verification Before Shipping

Run the `verify-stet` skill (`python3 .agents/skills/verify-stet/scripts/verify_stet.py`, documented in `.agents/skills/verify-stet/SKILL.md`) before committing or shipping changes across `crates/`, `packages/`, or `contract/`.

## GBrain Search Guidance (configured by /sync-gbrain)
<!-- gstack-gbrain-search-guidance:start -->

This worktree's pinned code source (`stet`) answered a source-scoped page read. This
does not verify semantic search or write availability. Prefer gbrain over Grep
when the question is semantic or when you don't know the exact identifier yet;
if a query fails, report that failure rather than assuming the index is healthy.

**This worktree is pinned to a worktree-scoped code source** via the
`.gbrain-source` file in the repo root (kubectl-style context).
`/Users/peterwei/.bun/bin/gbrain code-def`, `code-refs`, `code-callers`, `code-callees`, `search`, and
`query` from anywhere under this worktree route to that source (`stet`) by default —
or pass `--source stet` when running from a parent directory such as `/Users/peterwei/wokshop`.

Prefer gbrain when:
- "Where is X handled?" / semantic intent, no exact string yet:
    Use `gbrain` MCP `search` / `query` (or `/Users/peterwei/.bun/bin/gbrain search "<terms>" --source stet`)
- "Where is symbol Y defined?" / "What calls Y?" / blast radius:
    Use `gbrain` MCP code-graph tools (`code_def`, `code_refs`, `code_callers`, `code_callees`, `code_blast`, `code_flow` — discoverable via `request_tools` on the `gbrain` MCP server so queries run inside the live PGLite owner without lock contention)
- "What did we decide last time?" / cross-session decisions, plans, learnings:
    Use `gbrain` MCP tools (`recall`, `search`, `get_page`, `remember`, `put_page`)

Grep is still right for known exact strings, regex, multiline patterns, and
file globs. Run `/Users/peterwei/.bun/bin/gbrain sync --source stet --strategy code --yes` after commits (or add `--working-tree` to sync uncommitted edits).

<!-- gstack-gbrain-search-guidance:end -->
