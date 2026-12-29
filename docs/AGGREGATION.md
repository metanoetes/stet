# Stet Multi-User Aggregation & Meme-Graph Overlap Architecture

**Status:** Architecture RFC / Design Spec (2026-12-25). Read alongside [PROTOCOL.md](./PROTOCOL.md) (`stet-core/v1` + `stet-trace/v1`), [SECURITY.md](./SECURITY.md) (trust boundaries), and [SPEC.md](../SPEC.md) (§9.5–§9.6 superposition, alignment, Census packs, and memetic chromosomes).

---

## 1. Core Decision: Decentralized Signing + Curated, Forkable Aggregation

Stet deliberately splits **authorship truth** from **collective aggregation** across two layers with opposite centralization properties:

1. **Decentralized Signing (Canonical Truth):** Every user owns their cryptographic identity and signs their own primary records locally.
2. **Centralized Control First, Forkable by Protocol (Derived Views):** Curation, semantic alignment, and $N$-person graph aggregation run on a hosted **Stet Aggregator / Field Observatory** that we operate first—and publish back as standard signed Stet overlay slices that any third party can verify, mirror, or replace.

### Why Neither Pure Extreme Works

| Model | Failure Mode for Stet |
|---|---|
| **Purely Centralized** *(platform holds keys & vault)* | Breaks Stet's core trust boundary. Authors will not entrust private keystroke traces, deleted negative space (`vault_only`), or raw LLM prompts to a SaaS that can silently alter their canon or lock in their graph. |
| **Purely P2P / Client-Only Aggregation** *(each laptop aligns $N$ peers locally)* | Breaks **machine-generated meme-graph overlap**. Each user's local LLM compiler emits different labels in different embedding spaces (`#institutional-decay` vs. `#bureaucratic-sclerosis`), laptops sleep, and uncurated open networks drown in Sybils and AI slop. |

This limitation is visible in the current local baseline:
- `cross_slice_superposition_in` (`crates/stet-vault/src/v8/mcp_tools.rs`) currently matches peers only on identical content-addressed `node.id`s or exact normalized `#meme` label strings.
- `plan_stacked_peer_crossover_in_conn` (`crates/stet-vault/src/v8/crawler.rs`, `Chiasma` species) performs pairwise local `fnv1a-384-v1` stem/vector proximity against imported `peer_slice_records`.

Scaling from 1-to-1 exact-label diffs to genuine **$N$-person meme-graph superposition** requires **one uniform neural embedding space**, always-on alignment compute, and an explicit curation gate—while keeping primary authorship strictly user-signed and portable.

---

## 2. The Three-Layer Trust Split

| Layer | Control Model | Responsibilities | Hard Guarantee |
|---|---|---|---|
| **1. Authorship & Identity** | **Decentralized** (user holds keys) | Silent local NIP-06 `secp256k1` root keypair (`m/44'/1237'/0'/0/0`) for zero-friction onboarding, optional external signers (NIP-07 / NIP-46 bunker / hardware) for power users, derived child keys (`Delegation`), signed `Node`/`Arrow`/`Attestation`, and optional `stet.trace.v1` commitments. | No server or aggregator can ever forge a quote, impersonate an author, or access `vault_only` data. |
| **2. Ingestion & Curation Gate** | **Our centralized control** (policy-driven, replaceable) | Cryptographic verification on ingest, provenance floor (`traced` vs. `signed`), invite / Web-of-Trust admission rings, anti-slop & Sybil rate limits, and strict quarantine of `bot`/`proxy_sim` traffic into its own lane. | Objects remain portable and directly addressable by ID anywhere, while **inclusion in our aggregate/group queries is gated by curation**. |
| **3. Alignment & Aggregation Engine** | **Our centralized compute, verifiable signed output** | Runs one canonical embedding + concept-alignment + edge-superposition pipeline over the curated public corpus. Publishes results as signed Stet overlay records (`aliases`, aggregate concept hubs, superposition snapshots) under the Aggregator's own `secp256k1` pubkey. | Every aggregate claim traces back to original BIP-340–signed user witnesses. Anyone who disagrees with our alignment or curation policy can run their own Aggregator over the same public streams. |

---

## 3. Two-Plane Architecture: Primary Plane vs. Aggregate Concept Plane

An Aggregator never mutates or overwrites a user's signed records. Instead, it treats all ingested user slices as the immutable **Primary Signed Plane** and projects them upward onto a derived **Aggregate Concept Plane**:

```text
  User A (local vault)              User B (local vault)              User C (privacy-preserving)
  prose + local #memes + arrows     prose + local #memes + arrows     ephemeral_ghost stances
               │                                 │                                │
               └──────────► push public .stet.jsonl / NIP-01 events ◄─────────────┘
                                                 │
                                                 ▼
                     ┌───────────────────────────────────────────────────────┐
                     │        Stet Aggregator / Observatory (Ours First)     │
                     │ 1. Verify BIP-340 sigs, Delegations, stet.trace.v1    │
                     │ 2. Apply Curation Gate (human_traced / WoT / caps)    │
                     │ 3. Embed in ONE shared neural vector space            │
                     │ 4. Align via 3-tier anchor stack → Aggregate Concepts │
                     │ 5. Superimpose directed edges across typed channels   │
                     │ 6. Sign & publish immutable Aggregate Slice Snapshots │
                     └───────────────────────────┬───────────────────────────┘
                                                 │
                                                 ▼
                      imported locally into `peer_slice_records`
                      (`<slice_context trust="untrusted_peer">`, never mutates `solo`)
```

**Core modeling rule for machine-generated memes:**
Treat each user's locally compiled `#meme` graph as a *signed reading* (`author_role = bot`, delegated by the user, or human-attested `canon`) rather than a globally canonical identifier. Because primary prose blocks, Census answers, and explicit stance arrows are signed by the user, the Aggregator can align local memes *and* run uniform concept extraction over raw public prose—always citing the user's exact signed `node_id` as the immutable witness.

---

## 4. Designing Multi-Person Meme-Graph Overlap (3 Stacked Tiers)

Overlap across independent minds should never rely solely on flat hashtags or brittle string equality. Stack three alignment mechanisms from highest structural precision to highest semantic recall:

### Tier 1 — Exact Structural Loci (Zero-Ambiguity Anchors)

These create immediate, deterministic graph intersections on Day 1:

1. **Shared Census Prompt IDs:** Content-addressed prompt nodes (`Genesis Census v1` or any community-authored Census pack) guarantee that every participant voting (`prefers`/`rejects`), stating (`replies_to`), or forking (`forks_from`) attaches to the exact same `prompt_id`.
2. **Shared External Citations:** Canonical URLs, DOIs, book passages, and cited public blocks (`cite_external_source`) anchor disparate essays to identical targets.
3. **Direct Cross-Author Arrows:** Signed `replies_to`, `forks_from`, `supports`, `contradicts`, or `synthesizes` arrows targeting another peer's public `node_id`.

Tier 1 solves cold-start sparsity and supplies ground-truth structural bridges that calibrate fuzzy clustering in Tier 2.

### Tier 2 — Cross-Author Concept Alignment (The Shared Concept Plane)

To reconcile divergent machine-generated labels across vaults without imposing a rigid upfront taxonomy, generalize `v8::sleep::align_memes` (`crates/stet-vault/src/v8/sleep.rs`) from intra-vault consolidation to cross-author alignment on the Aggregator:

1. **Preserve local memes as witnesses:** Keep every author's local `#meme` phrasing and verbatim grounding quotes intact.
2. **Run a 3-signal alignment pass in one uniform space:**
   - **Signal 1 — Shared Neural Embeddings:** Embed each meme's context-free `statement` (`definition`) plus its grounding verbatim prose witnesses in **one Aggregator-controlled embedding space** (avoiding cross-client embedding mismatch).
   - **Signal 2 — Structural Neighborhood Overlap:** Boost pairs that attach to the same Tier-1 Census prompts, external citations, or already-aligned neighboring concepts.
   - **Signal 3 — Load-Bearing Variant Tie-Breaker (`SPEC.md` §9.6):** For high-similarity candidate pairs, compare stance topology across authors/cohorts (optionally assisted by a cheap LLM equivalence judge):
     - **High semantic similarity + identical stance topology** → collapse into one **Aggregate Concept** (`Aggregate Hub C` ← aggregator-signed `associative.aliases` ← local meme nodes).
     - **High semantic similarity + divergent stance topology** → keep distinct as sibling nuance concepts (`forks_from` / `stet:nuance_of`), because the phrasing split carries real epistemic difference.
3. **Optional raw-prose fallback:** For users who publish signed public blocks without running a local LLM compiler, the Aggregator can run its canonical extractor over their signed blocks, emitting aggregator-signed `tagged_with` / argument arrows witnessed by the user's original signed `block` IDs.

### Tier 3 — Directed Edge Superposition (Aggregate Wiring, Not Tag Clouds)

Two authors sharing a `#meme` tag is weak signal; how they **wire concept $C_i$ to concept $C_j$** is the graph. Once local memes project onto Aggregate Concepts $(C_i, C_j)$, superimpose all contributing arrows onto typed edge bundles between $C_i$ and $C_j$:

1. **Never average opposite stances to zero.** Maintain separate signed channels per ordered concept pair $(C_i, C_j)$:
   - **Support channel:** `supports`, `stet:entails`, `stet:evidence_for`, `stet:premise_of`
   - **Opposition channel:** `contradicts`, `stet:objection_to`, `stet:falsifier_of`, `rejects`
   - **Synthesis & evolution channel:** `synthesizes`, `abstracts`, `supersedes` *(highest-value discoveries: nodes that resolve or transcend an active fault line)*
2. **Spread over burstiness (anti-dominance weighting):**
   - Weight each edge contribution by distinct `(author_root_pubkey, utc_session_day)` with sublinear / capped per-author contribution so one prolific author or automated loop cannot swamp the aggregate.
3. **Stratified provenance lanes (never mix humans and bots):**
   Every aggregate bucket retains counts and weights broken down by cryptographic actor/provenance tier:
   - **Lane 1 — `human` + `traced` (`stet.trace.v1` verified):** Default highest-trust human consensus lane.
   - **Lane 2 — `human` + `signed`:** Signed human claims without trace commitments.
   - **Lane 3 — `human_accepted_ai`:** Explicitly accepted AI-assisted prose (`stet_composition` / delegated actor).
   - **Lane 4 — `bot` / `proxy_sim`:** Quarantined from human consensus by default, yet preserved as a first-class queryable lane so users can explicitly compute **`Human Aggregate − LLM Aggregate`** differentials (observing LLMs in aggregate just as LLMs observe humans).

#### Core Analytical Outputs of the Superposition

- **Constructive Attractors (Consensus):** High distinct-human support mass with low opposition variance across cohorts.
- **Fault Lines (Live Polarities):** High mass on *both* support and opposition channels (or competing `prefers` formulations) surfaced as high-energy tension rather than canceled out.
- **Bridging Nodes / Chiasmata:** Concepts, formulations, or `synthesizes` nodes that earn positive constructive support across otherwise opposing opinion clusters.
- **Differentials (`Slice A − Slice B`):** Structural topology subtraction across cohorts, across time windows (`valid_from` / `valid_until`), between `Solo − Global`, or between `Human − LLM`.
- **Topic Pulse:** Rolling distinct-writer velocity (1h / 24h / 7d) stratified by `human` vs. `bot` so synthetic swarms cannot manufacture artificial cultural spikes.

---

## 5. Curation, Sybil Defense & Privacy-Preserving (`ephemeral_ghost`) Participation

### Direct Addressability vs. Curated Aggregates

Borrowing the relay-sovereign separation:
- **Direct lookup:** Any valid signed record remains portable across static `.stet.jsonl` files, Git repos, and Nostr relays regardless of our Observatory.
- **Curated aggregate views:** Inclusion in *our* Observatory's global superposition, Topic Pulse, and cohort clusters is governed by explicit, published curation policies:
  1. Strict cryptographic verification (RFC 8785 JCS digest + BIP-340 Schnorr signature + valid `Delegation` chain).
  2. Default human-aggregate floor (`human` + `traced`, or membership in a curated / Web-of-Trust ring).
  3. Per-author rate caps and distinct-day spread weighting.
  4. Transparent policy metadata embedded in every published Aggregate Snapshot so clients always know *which* curation filter produced the numbers.

### Privacy-Preserving Aggregation (`ephemeral_ghost`)

Users may want their stances counted in collective distributions (e.g., sensitive Tier-2/Tier-3 Census prompts) without linking those stances to their persistent `root_pubkey`:
- `crates/stet-vault/src/v8/privacy.rs` already emits trace-stripped, day-coarsened, unlinked `ephemeral_ghost` records for `obfuscated` threads.
- **The Sybil trade-off:** Because `ephemeral_ghost` uses unlinkable throwaway keys, an adversary could flood anonymous stances unless submission is rate-gated.
- **Mitigation paths:**
  - *Simple v1:* Keep `ephemeral_ghost` in a separate, explicitly labeled anonymous bucket with strict per-IP / invite-code submission limits and zero bleed into the verified `human_traced` lane.
  - *Stronger v2:* Issue **blind / unlinkable one-time admission tokens** (e.g., blind-signature or Privacy Pass–style quota tokens per verified root key per Census pack / epoch) so the Aggregator can prove *"this ghost stance came from a distinct eligible human"* without learning *which* human.

---

## 6. Feedback Loop Back Into Local Vaults (Zero Contamination)

The Aggregator does not lock collective intelligence inside a centralized web UI. It publishes **signed, immutable Aggregate Slice Snapshots** (standard `.stet.jsonl` bundles or queryable HTTP/Nostr feeds) containing:
- Aggregate Concept hubs (`kind = motif` / `meme`) + aggregator-signed `aliases` mappings
- Weighted superposition summary arrows with provenance-lane counts and sample signed witness IDs
- Optional cohort/cluster slices (`agg:global`, `agg:census-v1`, `agg:cluster-<id>`)

A user's local `stet` engine pulls snapshots directly into the existing isolated `peer_slice_records` ledger (`trust = "untrusted_peer"`, enforcing Trust Boundary B3 in [SECURITY.md](./SECURITY.md)):
- **`solo` stays sovereign:** Imported aggregate snapshots never mutate local `nodes`, `arrows`, `canon` standing, or `taste_rules`.
- **`compute_superposition("solo", "agg:global")`:** Immediately surfaces where the user agrees with consensus, sits on a live fault line, or holds an unrepresented differential.
- **`get_topic_brief(..., peer_slice_id = "agg:global")`:** Injects fenced `<slice_context trust="untrusted_peer">` peer fault lines alongside `<self_context>` live canon.
- **`Chiasma` crawler (`crates/stet-vault/src/v8/crawler.rs`):** Walks imported aggregate concepts to surface high-proximity unexplored neighbor concepts (`UnexploredRelation` findings in `subconscious_inbox`) without requiring a social feed.

---

## 7. Open Design Decisions to Lock Before Building the Aggregator

Before implementing the hosted Aggregator service (`stet-observatory` / `stet-vault --mirror`), lock these three product levers:

1. **Primary Unit of Upload:**
   - **Option A (Recommended):** Users upload signed `public` **prose blocks + Census votes + explicit stance arrows** (plus optional local `#meme` graphs as hints). The Aggregator runs one uniform concept-extraction & alignment pass so every participant lands in the same semantic resolution with verifiable verbatim quotes.
   - **Option B:** Users upload *only* locally extracted `#meme` graphs (no prose). Higher default privacy for non-Census writing, but noisier alignment and no verbatim witness verification for third parties.
2. **Default Observatory Admission Policy:**
   - Accept all valid signed objects for direct ID lookup vs. require **invite / Web-of-Trust** or **`stet.trace.v1` human-traced proof** for inclusion in the default global aggregate (with `bot` / `proxy_sim` always split into a separate toggleable lane).
3. **`ephemeral_ghost` Sybil Policy:**
   - Ship v1 with a quarantined anonymous lane + invite/rate caps, or require blind one-time tokens from day one before mixing ghost counts into demographic slices.

---

## 8. Recommended Rollout Sequence

1. **Snapshot Wire Extension (Zero New Core Record Types):** Define the metadata schema inside standard `stet.node.v1` / `stet.arrow.v1` envelopes for Aggregator-signed concept hubs, `aliases` alignment overlays, and per-lane superposition weights (`human_traced`, `human_signed`, `human_accepted_ai`, `bot`).
2. **Upgrade Local `compute_superposition` (`v8/mcp_tools.rs`):** Teach cross-slice superposition to consume aggregator-signed `aliases` overlays and stratified provenance-lane weights in `peer_slice_records`, replacing exact-string-only `#meme` matching.
3. **Single Hosted Aggregator (`stet-mirror` / Observatory MVP):** Ingest opted-in `.stet.jsonl` pushes and NIP-01 Nostr relays (`v8/nostr.rs`), verify signatures + `stet.trace.v1`, run one shared neural embedder + 3-signal cross-author `align_memes`, and serve signed Aggregate Slice Snapshots over static HTTP + Nostr.
4. **Multi-Aggregator / Community Mirrors:** Allow any community (research lab, reading group, Census host) to run the exact same open Aggregator binary with its own curation policy and pubkey, letting local clients subscribe to multiple overlays simultaneously.
