# WP3 host port — implementation contract

Status: WP3. The DSH Host plugin owns the vault key and one sidecar process. The browser never opens
SQLCipher and never receives the key. `POST /api/stet` accepts `{ "method": string, "params": {} }`
and returns `{ "ok": true, "value": ... }` or `{ "ok": false, "error": { "code", "message" } }`.

## Sidecar

`crates/stet-vault/src/bin/stet-vault-host.rs` is a JSON-lines executable. Startup takes
`STET_VAULT_DB` and `STET_VAULT_KEY_HEX` from the environment (the key is never put in argv).
Each stdin line is `{ "id": n, "method": string, "params": {} }`; each stdout line is
`{ "id": n, "ok": true, "value": ... }` or `{ "id": n, "ok": false, "error": ... }`.
Stdout is protocol only; diagnostics go to stderr. `shutdown` closes the vault and exits.

## DSH HTTP methods

- `state` — `{ author_pubkey, active_profile, posts, edges, bursts, cards }` where each post carries
  `post_id, parent_post_id, board, visibility, vault_only, created_at, author_pubkey, tx_id, nodes`
  and each node is `{ node_id, ordinal, kind, text, attribution_json, tx_id }`. Only the latest
  `post_nodes` projection per post is sent. Edges carry their locked fields plus
  `votes: {up, down, score, mine}` and `walks: {out, in, total}`; bursts carry the locked
  `bursts` columns plus `snapshot_json`. `cards` carries the visible margin-card rows
  (`card_id, post_id, target_node_id, author_pubkey, recipe, kind, body, diff, rationale, evidence,
  evidence_json, status, created_at, resolved_at, resolved_by, resolution_tx_id`), sorted by
  `(created_at, card_id)`. Cards for a `vault_only` subtree are omitted by the read gate.
- `createPost` — params `{ parent_post_id: string | null, text: string }`. Creates the post and a
  human-authored initial change, projects its node (or no nodes for empty text), returns
  `{ post_id, tx_id }`. The host mints ids and supplies the stored human actor; the browser never
  chooses an author.
- `createEdge` — params `{ source_post_id, target_post_id, edge_type, rationale? }`. Inserts a
  human-authored `post_edges` row with a minted `e_…` edge id and returns the full edge object.
  Missing posts, a self-edge, or an invalid `edge_type` fail before insertion. For a canonical
  `next` edge the host enforces one outgoing `next` per source and rejects a cycle; `starts` is
  likewise unique per source. Other edge types, including `tag`, may repeat and may point at a
  trivial tag post. The vault store still decides human/bot status defaults and provenance.
- `proposeEdge` — the same params as `createEdge`, but uses the local bot actor (a child of the
  human actor) as author. The store therefore inserts it as `proposed`; it never consumes the
  canonical `next`/`starts` slot. This is what the agent-facing `stet_link` DSH tool calls.
- `setEdgeStatus` — params `{ edge_id, status: "canon" | "pruned" }`. The human's standing
  decision. Returns the full edge. `canon` re-validates one outgoing canonical `next`/`starts` per
  source and `next`-chain acyclicity before updating; a proposed `next` can be rejected as
  `edge_conflict` and remains proposed. `pruned` frees the slot. Invalid statuses fail
  `invalid_params`; missing edges fail `edge_not_found`.
- `voteEdge` — params `{ edge_id, value: -1 | 0 | 1 }`. A human actor casts, changes, or clears
  (value 0) their vote on the Arrow itself; returns the updated edge with vote/walk aggregates.
  Voting never changes `status`. A missing edge is `edge_not_found`; other values are
  `invalid_params`.
- `recordEdgeWalk` — params `{ edge_id, direction: "out" | "in" }`. Records one human clickthrough
  in the named direction and returns the updated edge. Out is source→target; in is target→source.
  Walks are append-only and never change `status`. Missing edges are `edge_not_found`.
- `updatePost` — params `{ post_id, base_tx_id, text, nodes? }` where `base_tx_id` is the tab's
  captured latest `tx_id` and `nodes` is an optional ordered projection of
  `{ node_id, ordinal, kind: "paragraph" | "heading", text, attribution_json? }`. Appends a new
  human-authored change and returns `{ post_id, tx_id }`. A mismatched `base_tx_id` fails with
  `stale_base` and does not change the post. Omitted `nodes` becomes one paragraph node (or none for
  empty text); an explicit empty array clears the projection. This is how an opened document tab
  saves without overwriting a newer revision.
- `acceptMarginCard` — params `{ card_id, text? }` for a proposed `inline_edit` card. It requires
  the card's `diff.from` to equal the current target-node text, then appends a human-authored change
  preserving every current node. Without `text` it applies `diff.to` and marks the card `accepted`;
  with human `text` it marks it `modified`. Returns `{ card_id, status, tx_id }` and records a
  positive `acceptance` taste-evidence row. Comment cards have no text to apply and fail
  `card_not_actionable`.
- `dismissMarginCard` — params `{ card_id }` for a proposed card. Marks it `dismissed` without a
  body change, returns `{ card_id, status: "dismissed" }`, and records a negative `rejection`
  taste-evidence row.
- `reanalyzeTaste` — params `{ scope?: "global" | "project" | "document", scope_ref?: string,
  manual?: boolean }`. With no scope it checks global, every project board, and every document;
  with a scope it checks that one (non-global scopes need `scope_ref`). The DSH import board
  (`board = "dsh"`) is left out of the default enumeration and of the `global` corpus: imported
  prompts and responses are the model's conversation, not the author's writing, so they never
  enter taste unless a caller names that board or document explicitly. Each check applies the
  deterministic 5-minute debounce / 24-hour re-check policy, runs the full-corpus analyzer only when
  due, saves immutable snapshots, and returns `{ checked, manual, snapshots: [...] }` with the
  resulting snapshot identities. `manual: true` bypasses the elapsed gate; unchanged content still
  returns the existing snapshot. The Host runs it about one second after startup and every five
  minutes (overlap-suppressed, cleaned up with the plugin effect); the **Reanalyze my voice** header
  button calls it with `manual: true`.
- `setActiveProfile` — params `{ profile: "summoned" | "drafting" | "revising" }`. In-memory for
  the sidecar session (default `summoned`; not persisted across sidecar restart). Returns
  `{ active_profile }`; `state.active_profile` reports the same value.
- Host-only active-mode phase RPCs (deliberately not in `STET_METHODS`; the Host orchestrator calls
  them over the sidecar protocol): `activePrepare { post_id, burst_id }` (vault-only gate, context
  hydration, `prepare_automatic`; returns `{ claimed, claim_token, claim }` or `{ claimed:false,
  outcome }`), `activeAdvanceGate { claim_token, post_id, raw_reply? | transport_error? }`
  (`complete_gate`; returns `{ proceed, gate_card? }` or `{ proceed:false, outcome }`),
  `activeCommitDraft` (validates the draft, calls `complete_draft`, persists the resulting card via
  `Vault::add_margin_card` and links the runner card; returns `{ committed:true, card }`), and
  `activeAbort { claim_token, post_id }` (clears in-flight while keeping the consumed burst claim).
  These routes rehydrate unresolved/cooldown state from stored cards on sidecar startup and sync
  Accept/Dismiss decisions back to the in-memory runner.
- Host-only semantic-lineage RPCs (also excluded from `STET_METHODS`): `lineagePrepare { post_id,
  burst_id }` checks the export gate, requires a high-friction burst not already classified, reads
  matching before/after text from `change_bytes.lineage_edits`, and returns `{ eligible:true, token,
  request }` or `{ eligible:false, reason }`. `lineageCommit { token, raw_reply? | transport_error? }`
  parses exactly one lineage/NO_OP reply, inserts at most one immutable `lineage_nodes` row, and
  returns `{ stored, outcome }`. `lineageAbort { token }` clears a pending request. The Host lineage
  orchestrator runs this for post-ingest high-friction bursts and cancels on `updatePost`.
- `cueTurn` — params `{ post_id }`. Creates an empty child post under that parent and returns
  `{ post_id, tx_id }`. This is the Cue Turn action.
- Host-only DSH turn import (also excluded from `STET_METHODS`; the plugin's DSH session hook
  calls it over the sidecar protocol through `hostCall`): `importDshTurn { session_id, turn,
  prompt_text, response_text, started_at_ms, outcome, ended_at_ms?, prompt_event_seqs?,
  response_event_seqs?, prompt_message_ids?, response_message_ids?, provider?, model?,
  parent_session_id?, extractor_version? }`. The plugin extracts clean text (the user's prompt and
  the concatenated visible assistant text of the turn); DSH internals never cross the boundary.
  One `stet-vault` writer transaction writes a `dsh_prompt` post authored by the local human actor
  and a `dsh_response` post authored by the local bot actor (board `dsh`, roots, `canon`,
  `source_ref = dsh:v1:<session>:t<turn>:prompt|response`, turn metadata and content hash in
  `source_meta_json`), their first changes with the paragraph projection, and the structural
  Arrows `response --answers--> prompt`, `prompt --next--> response`, plus
  `previous_message --next--> prompt` when an earlier turn of the session was imported. These
  Arrows are `canon` facts authored by the bot with `data_json.origin = "dsh_import"` — the one
  trusted path that writes bot-authored canon rows; every active-graph invariant still applies,
  so a manual Arrow on a structural slot fails the import with `edge_conflict` and writes nothing.
  Returns `{ prompt_post_id, response_post_id, prompt_tx_id, response_tx_id, answer_edge_id,
  next_edge_ids, already_imported }`. Ids are derived from the source refs, so a repeated call
  with the same text returns the same ids with `already_imported: true` and writes nothing;
  different text or a half-imported pair is `import_conflict`. `outcome` must be a DSH
  `turn/end` kind (`completed`, `aborted`, `blocked`, `error`, `max-tokens`, `interrupted`,
  `forked`); `ended_at_ms` defaults to `started_at_ms`; the arrays default to empty; blank
  optional strings are stored as absent; a missing `extractor_version` is recorded as `unknown`.
  Malformed params fail `invalid_params` before anything is written.
  The plugin's session hook (`host/dsh-import.js`) calls it from `ctx.on('session/event')`: on
  every `turn/end` it reads the turn's own events (`session.readEvents(session.inheritedEventCount,
  event.seq + 1)`, never the inherited prefix of a fork), builds the prompt from `user/message`
  events whose `source.kind === 'user'` (injected context, skills and notices are excluded; several
  human messages are joined with blank lines into one prompt) and the response from every
  non-empty `assistant/message` across the turn's steps (reasoning, tool calls and system content
  stay in DSH; the last message's provider/model is recorded), then calls `importDshTurn` with
  `extractor_version = "dsh-turn-v1"`, `started_at_ms = turn/start.time`,
  `ended_at_ms = turn/end.time` and `outcome = turn/end.reason.kind`. A turn with no human prompt
  text or no visible response text is skipped (logged at info). Imports are serialized per
  session so the store's `next` chain sees turns in order; `subagent` sessions (`origin` or
  `delegationDepth > 0`) are never imported, while ordinary, `side` and `rewind` sessions are
  (own events only). A refused import is logged at warn with the store's code; the listener
  never throws into DSH. `config.dshImportEnabled = false` removes the hook. **Board
  isolation:** `state` and `agentState` still return the `dsh` posts (the DSH read tools can find
  them for retrieval), the browser keeps them out of the main Stet thread (`threadPosts` in
  `src/plugin.js`) until a DSH lens exists, and the taste corpus excludes them by default.
- `prunePost` — params `{ post_id }`. Sets visibility to `pruned` without changing its parent,
  children, or edges; returns `{ post_id, visibility: "pruned" }`.
- `ingestPulse` — params `{ post_id, batch }`, where `batch` is the canonical `stet.pulse.batch.v1`
  object from `@stet/pulse`. The host validates and stores the batch, then deterministically
  derives any closed `DiffSnapshot` from the available batch via `stet_vault::burst` and stores it
  through `Vault::insert_burst` (with the enclosing change tx and a live node anchor). Returns
  `{ accepted: true, burst_ids: number[] }`. It must not require a browser key and must fail closed
  without writing a partial burst.
- `state` is also the refresh call after every mutation.
- Retrieval reads (schema v7, `docs/CORE_SCHEMA.md` §4.6). They are agent/export surfaces: a post
  that is pruned or inside a `vault_only` closure never appears, and an Arrow is followed only
  when both endpoints are exportable. Numeric bounds are **clamped** into range (below-range or
  wrong-typed values are `invalid_params`) and the effective values are echoed back.
  - `search` — params `{ query, limit? }`. `query` is non-blank (≤ 4096 chars) and reduced to
    alphanumeric terms, so punctuation and FTS syntax characters are harmless (a query with no
    alphanumeric character is an empty result, not an error). `limit` defaults to 10, clamped to
    1..=100. Returns `{ hits: [{ post_id, node_id, kind, rank, score, bm25, excerpt, role, board }],
    total, terms, limit }` — one hit per matching node, best first; `score` is bm25 normalised into
    `[0, 1)` (comparable within one query), `excerpt` short plain text.
  - `walk` — params `{ seed_ids, edge_types?, direction?, max_depth?, max_nodes?, include_proposed?,
    max_degree? }`. `seed_ids` is 1..=16 post ids (missing → `post_not_found`; non-exportable →
    dropped and counted). `edge_types` defaults to `subtag_of, alias_of, answers, next, supports,
    contradicts, depends_on, synthesizes, echoes` (margin/discourse verbs only when named; `"all"`
    lifts the filter). `direction` is `out|in|both` (default `both`); `max_depth` 1..=5 (default 2);
    `max_nodes` 1..=100 (default 30); `max_degree` 1..=64 (default 12); `include_proposed` default
    true (pruned Arrows are never followed). Returns `{ nodes, edges, paths, stats, applied }`:
    nodes in discovery order with `post_id, depth, role, board, visibility, created_at, source_ref,
    title, via_edge_id`; `edges` the Arrows followed in the `edge_json` shape plus `direction`
    (`out` = travelled source → target); `paths` the first path per node; `stats` the counters;
    `applied` the effective parameters.
  - `buildContext` — params `{ query?, seed_ids?, token_budget?, include_proposed?, candidate_limit?,
    now_ms?, expansion_depth? }`. `token_budget` defaults to 1200 (clamped 200..=4000),
    `candidate_limit` to 24 (1..=100), `expansion_depth` to 2 (1..=3), `now_ms` to the host clock.
    Returns `{ packet, items, stats }`: `packet` is plain text with an XML-like wrapper (text
    escaped), `""` when nothing qualified; `items` carry `id` (`post#node`), `excerpt`, `score`,
    `hop`, `why`, `standing` (`proposed` is labelled, never promoted), `tokens`; `stats` reports
    `tokens` (always `<= budget`), `candidates`, `seeds`, `dropped_seeds`, `nodes`, `max_hop`,
    `items`, `dropped_budget`, `dropped_proposed_chain`, `dropped_no_text`. Nothing is injected
    anywhere; the future context provider decides what to do with the packet.
  - `rebuildSearchIndex` — no params. Drops and rebuilds the FTS5 index from `post_nodes` in one
    transaction; returns `{ indexed_rows }`.

The route also exposes a Host-only `hostCall` helper that bypasses the browser `STET_METHODS`
allowlist for the phase RPCs and returns the same success/error envelope. Its optional
`onAfterCall(method, params, value)` hook runs asynchronously after a successful browser call; the
Host plugin enqueues returned `ingestPulse.burst_ids` into the Active Mode orchestrator and cancels
that post's in-flight model work after `updatePost`. The orchestrator uses
`host/active-llm.js` with the optional DSH `llm` and `agentDefaultModel` services (per-stage config
override first), then drives `activePrepare → activeAdvanceGate → activeCommitDraft` with
`activeAbort` cleanup. With no configured model route it stays silent and makes no phase calls.

Accepting an inline card runs atomically in one `stet-vault` writer transaction via
`Vault::apply_margin_card`: the store re-validates the human actor, card status/kind, target node,
and unchanged `diff.from` text, appends the human-authored change with the updated `post_nodes`
projection, and resolves the card (`accepted` or `modified`) with `resolution_tx_id` set to the new
`tx_id`. Any validation or write failure rolls back the transaction so no partial body change or
card resolution is committed. The host then records the idempotent `acceptance` taste-evidence row
against that `tx_id`.

## Browser UI

Registers a root `main` panel with key `stet` and a `sidebar.panellist` entry with id/order/label.
It renders the causal tree from `parent_post_id` (no use of edges for nesting), settled post bodies
from node text as Markdown (pruned posts show a collapsed stub while children stay visible), canonical
edge flairs, Reply, Prune, Cue Turn, a Reader Mode toggle, and a single active composer. An
**Arrows** toggle switches to a read-only lens over `post_edges` (grouped by `edge_type`, with
direction, status and rationale); its small form creates `tag`, `next` or `starts` edges through
`createEdge`, then reloads state. Each Arrow also has human-only **Canonize** (only while
`proposed`) and **Prune** actions through `setEdgeStatus`, a vote tally with **Upvote**/**Downvote**
buttons, walk totals, and clickable source/target endpoints. Following an endpoint calls
`recordEdgeWalk` (`in` to source, `out` to target), switches to Thread view, and reveals that post.
The **Threads** view follows canonical `starts` → `next` arrows into ordered chains, and lets the
human start a thread (thread post + first post) or append a `next` after a chain's last post.
Proposed margin cards from `state.cards`
render under their post: inline cards show their from→to diff with **Accept**, **Modify** (an editable
replacement) and **Dismiss**; comment cards offer **Dismiss** only. Each action calls the host and
refreshes state; Reader Mode hides the card suggestions. A live
**Active Mode** header selector exposes `summoned` (default), `drafting`, and `revising`; changing
it calls `setActiveProfile` and refreshes `state.active_profile`. A live
composer sends at least one canonical pulse batch through `ingestPulse` before it posts; posting uses
`createPost`. Existing posts can be opened in a document tab and edited through `updatePost`, with
per-tab draft state and the captured base transaction. `Inject document` inserts the text snapshot
of one or more other Stet posts at the cursor in one CM6 transaction (so one undo removes the whole
injection); it is paste, not a live graph link. Only the active composer owns editor/sensor resources.
