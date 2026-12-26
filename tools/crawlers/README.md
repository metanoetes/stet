# `wen` (文) & Memome Ribosome Harness (`harness.py`)

`wen` (**文**, *wén* — grain, pattern, character, classical text) is a subconscious Stet memome crawler species that moves stochastically across your active memome hotspots and raises bite-sized, structurally sharp snippets of classical Chinese philosophy (`典引`) and/or character paleography/etymology (`字解`) anchored directly onto the relevant topic.

With **`harness.py`** (the Memome Ribosome), crawler specifications live **inside the memome itself** as immutable, human-root-signed declarative gene nodes (`stet.crawler.gene.v1`), evolve bi-temporally via human-`canon` `supersedes` arrows, and are actuated over `vault.sock` with zero arbitrary code execution.

Zero third-party dependencies (Python 3.9+ stdlib only). Talks directly to the running Stet daemon over `vault.sock` with zero key exposure and zero edits to human prose.

## Quick Start — Memome-Hosted Gene Lifecycle (`harness.py`)

```bash
# 1. Plant `wen` v1 as an immutable human-signed gene node in your memome (tagged #crawler-gene)
tools/crawlers/harness.py plant --species wen --visibility staged

# 2. Inspect active genes, trust standing, lineage, and epigenetic regulation
tools/crawlers/harness.py genes
tools/crawlers/harness.py genes --all-versions

# 3. Actuate active root-signed genes straight out of the memome (dry-run preview)
tools/crawlers/harness.py actuate --species wen --steps 4
tools/crawlers/harness.py actuate --species wen --topic "listening and logos" --steps 2

# 4. Actuate and anchor snippets + `compiles_from` provenance arrows back to the gene node
tools/crawlers/harness.py actuate --species wen --steps 4 --emit

# 5. Evolve `wen` bi-temporally inside the memome (mints v2 + canon `supersedes` -> v1)
tools/crawlers/harness.py evolve wen --patch-json '{"default_steps": 6, "lang": "zh"}' --reason "more steps in Chinese"

# 6. Epigenetically silence or boost the crawler gene itself (without deleting history)
tools/crawlers/wen.py inhibit <gene_node_id> --hard --reason "pause wen"
tools/crawlers/wen.py promote <gene_node_id> --strength 3.0 --reason "boost wen cadence"
```

### Ribosome Trust & Security Invariants
- **Root-key ownership gate:** Only genes with `author_pubkey == vault.root_pubkey` and `author_role == "human"` are actuated. Bot-authored genes (`quarantined_bot`) and imported peer genes (`quarantined_peer`) are strictly inert data until you explicitly adopt/plant them locally.
- **Canon-only `supersedes` resolution:** Only `status == "canon"` `supersedes` arrows authored by `root_pubkey` between two trusted root genes advance the active edition. A bot-proposed `supersedes` arrow cannot hijack a crawler's prompt.
- **Zero code execution / zero endpoint exfiltration:** Forbidden keys (`code`, `exec`, `shell`, `endpoint`, `api_key`, `url`) are rejected; numeric fields are clamped; LLM routing always stays under Stet's local `get_model_routing`.
- **No taste pollution / no self-glossing:** Gene nodes carry `meta.exclude_from_taste = true` and `meta.stet_role = "crawler_gene"`, and both gene nodes and `#crawler-gene` are automatically insulated from hotspot seeding and walks.
- **Provenance closure:** Emitted snippets attach both `associative.<predicate>` -> `anchor_id` and `compilation.compiles_from` -> `gene_node_id`.

## Direct CLI (`wen.py`)

```bash
# 1. Inspect top ranked hotspots across your memome (read-only)
tools/crawlers/wen.py hotspots --limit 20
tools/crawlers/wen.py hotspots --focus memes
tools/crawlers/wen.py hotspots --focus essays
tools/crawlers/wen.py hotspots --focus prompts

# 2. Preview a 5-step hotspot walk (dry-run, no writes to vault)
tools/crawlers/wen.py crawl --steps 5

# 3. Jump straight to a specific topic neighborhood (<2s via search_field)
tools/crawlers/wen.py crawl --topic "listening and attention" --steps 3

# 4. Anchor accepted snippets directly into your Stet memome (proposed arrows only)
tools/crawlers/wen.py crawl --steps 4 --emit

# 5. Epigenetically steer where `wen` binds or avoids
tools/crawlers/wen.py promote <node_or_meme_id> --reason "active meditation"
tools/crawlers/wen.py inhibit <node_or_meme_id> --hard --reason "mute this region"
tools/crawlers/wen.py unflag <node_or_meme_id>

# 6. Review recently raised snippets and active cooldowns
tools/crawlers/wen.py history --limit 15
```

## How It Works

1. **Fail-Closed Privacy (`vault_only` & `pruned`):**
   Transitively propagates `vault_only`, `off_the_record`, `shredded`, and `pruned` exclusions down `parent_id`, `contains`, `replies_to`, and `forks_from` edges before scoring, walking, or calling any LLM. Bot-authored nodes (`author_role == "bot"`) are excluded from seeding and walks to prevent bot-to-bot echo loops.
2. **CTCF Noise-Hub Insulation:**
   Automatically insulates opaque date-filename `#meme`s (`YYYY-MM-DD...`), stopword/syntax tokens (`if`, `how`, `note`, `p pubkey`, `e event-id`, `brackets`, etc.), and unbacked mega-hubs (`tag_deg >= 75, ep_deg == 0`) so Markov walks and receptive-field patches never bleed across unrelated documents.
3. **Hotspot-Biased Stratum-Balanced Markov Walk:**
   Scores every eligible human locus across three strata (`meme`/`motif`, `essay` root & substantive `block`, and recent substantive `turn_user` prompts) using:
   - **Structural heat** (epistemic edge degree `stet:entails`/`supports`/`contradicts`/`supersedes`/`synthesizes`, IDF-damped tag degree, engagement)
   - **Two-timescale recency heat** ($t_{1/2} = 7\text{d}$ fast + $30\text{d}$ slow)
   - **Bivalent tension / poisedness bonus** (loci carrying simultaneous endorsement and contradiction/objection)
   - **Epigenetic binding with Human Epistasis** (human `inhibit >= 5.0` hard-silences to `0.0` including children; soft human `inhibit` caps automated `promote`)
   - **Exponential refractory decay** ($t_{1/2} = 72\text{h}$ after emit, $18\text{h}$ after `NO_OP`, persisted in `~/.stet/crawlers/wen_state.json`) plus same-run draft-family dampening so `wen` genuinely roams across distinct domains.
4. **TAD-Bounded Receptive-Field Patch + Pause-Release Gate:**
   Dilates a bounded patch around each landing locus (anchor + parent essay title + linked `#meme`s + typed epistemic arrows + deduplicated neighboring prose, halting at insulated walls). Skips code-heavy / shell-log patches deterministically with zero LLM calls.
5. **Productive Wisdom Boundaries (Anti-Cliché Glossator):**
   Routes through Stet's configured `compile` LLM slot (`deepseek-chat` by default via `get_model_routing`). Enforces strict JSON schema validation: requires verified CJK characters + pinyin with tone marks + exact classical source (`《说文解字》`, `《庄子》`, `《道德经》`, `《孟子》`, `《荀子》`, `《易经》`, `《传习录》`, `《文心雕龙》`, `《棋经十三篇》`, etc.), rejects fortune-cookie clichés and recently repeated characters, caps card length (`<= 960` chars), and surfaces explicit points of divergence (`Edge:`) rather than shallow perennialism.

## Native Rust `crawler.rs` / `memome.rs` Integration

`crates/stet-vault/src/v8/{schema,memome,daemon}.rs` natively implements `FindingKind::ChineseGloss` (`stet:chinese_gloss`), `v8_inbox_markers` (`chinese_gloss`), `list_memome_flags`, `set_memome_flag`, and `emit_crawler_finding`.

`wen.py` and `harness.py` emit directly into `v8_inbox_markers` via `emit_crawler_finding` (plus a `compilation.compiles_from` arrow back to the actuating `#crawler-gene` node), falling back to `propose_node` only on older daemons that do not expose `emit_crawler_finding`.

## Optional Background Scheduling

To let `wen` quietly wander hotspots on a schedule and anchor findings into your memome, add a LaunchAgent or cron job invoking:

```bash
python3 tools/crawlers/harness.py actuate --species wen --emit
```

## Tests

```bash
python3 -m unittest discover -s tools/crawlers -p 'test_*.py' -v
```
