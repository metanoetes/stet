#!/usr/bin/env python3
"""
harness.py — Stet Memome Ribosome (Declarative Crawler Gene Actuator).

Stores crawler definitions *inside* the Stet memome as immutable, human-root-signed
declarative gene nodes (`stet.crawler.gene.v1`), evolves them bi-temporally via
human-`canon` `supersedes` arrows, regulates them via epigenetic flags on the gene
node itself, and actuates them over `vault.sock` with zero arbitrary code execution.

Trust & Security Invariants (aligned with docs/SECURITY.md):
  1. Root-key ownership gate: ONLY genes with `author_pubkey == vault.root_pubkey`
     and `author_role == "human"` are eligible for actuation. Bot-authored genes and
     imported peer genes are strictly quarantined as inert data.
  2. Canon-only `supersedes` resolution: ONLY `status == "canon"` `supersedes` arrows
     signed by `root_pubkey` connecting two trusted root genes advance a gene's active
     edition. A bot-proposed `supersedes` arrow can NEVER hijack a crawler's prompt.
  3. Zero arbitrary code execution / zero endpoint exfiltration: genes are strictly
     validated declarative JSON specs clamped to safe bounds. Genes cannot run code,
     override LLM HTTP endpoints, or touch `vault_only` nodes.
  4. Provenance closure: every emitted finding carries both its hotspot anchor edge
     (`associative.<predicate>`) AND a `compilation.compiles_from` arrow pointing back
     to the exact immutable `gene_node_id` that actuated it.
  5. Epigenetic regulation of the crawler itself: human `inhibit >= 5.0` on a gene node
     silences that crawler cleanly without deleting its history; `promote` / soft
     `inhibit` modulates effective steps per actuation.

Zero third-party dependencies (Python 3.9+ stdlib only).
"""

from __future__ import annotations

import argparse
import json
import math
import re
import sys
from collections import defaultdict
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Sequence, Set, Tuple

sys.path.insert(0, str(Path(__file__).resolve().parent))
import wen  # noqa: E402

GENE_SCHEMA = "stet.crawler.gene.v1"
GENE_ROLE = "crawler_gene"
GENE_MEME_LABEL = "crawler-gene"

SPECIES_RE = re.compile(r"^[a-z][a-z0-9_-]{0,63}$")
PREDICATE_RE = re.compile(r"^[a-z][a-z0-9_-]{0,31}:[a-z][a-z0-9_-]{0,63}$")
FENCED_GENE_RE = re.compile(r"```stet-crawler-gene\s*\n(.*?)\n```", re.DOTALL)

VALID_FOCUS = {"all", "memes", "essays", "prompts"}
VALID_STRATA = {"meme", "essay", "prompt"}
VALID_LANGS = {"en", "zh"}


@dataclass
class CrawlerGeneSpec:
    schema: str
    species: str
    display_name: str
    predicate: str
    finding_kind: str
    focus: str
    stratum_cycle: List[str]
    default_steps: int
    walk_hops: int
    beta: float
    lang: str
    min_salience: float
    max_card_chars: int
    emit_refractory_hours: float
    noop_refractory_hours: float
    patch_max_nodes: int
    patch_max_chars: int
    require_cjk: bool
    banned_cliches: List[str]
    system_prompt: str
    notes: str = ""

    def to_dict(self) -> Dict[str, Any]:
        return {
            "schema": self.schema,
            "species": self.species,
            "display_name": self.display_name,
            "predicate": self.predicate,
            "finding_kind": self.finding_kind,
            "focus": self.focus,
            "stratum_cycle": list(self.stratum_cycle),
            "default_steps": self.default_steps,
            "walk_hops": self.walk_hops,
            "beta": self.beta,
            "lang": self.lang,
            "min_salience": self.min_salience,
            "max_card_chars": self.max_card_chars,
            "emit_refractory_hours": self.emit_refractory_hours,
            "noop_refractory_hours": self.noop_refractory_hours,
            "patch_max_nodes": self.patch_max_nodes,
            "patch_max_chars": self.patch_max_chars,
            "require_cjk": self.require_cjk,
            "banned_cliches": list(self.banned_cliches),
            "system_prompt": self.system_prompt,
            "notes": self.notes,
        }


def default_wen_gene_spec(lang: str = "en") -> CrawlerGeneSpec:
    """Canonical declarative gene for `wen` (文 — Chinese Thought & Character Glossator)."""
    return CrawlerGeneSpec(
        schema=GENE_SCHEMA,
        species=wen.SPECIES,
        display_name="Wén (文) — Chinese Thought & Character Glossator",
        predicate=wen.PRED_CHINESE_GLOSS,
        finding_kind=wen.FINDING_KIND_CHINESE_GLOSS,
        focus="all",
        stratum_cycle=["meme", "essay", "prompt", "essay", "meme", "prompt"],
        default_steps=4,
        walk_hops=1,
        beta=1.35,
        lang=lang if lang in VALID_LANGS else "en",
        min_salience=wen.MIN_GLOSS_SALIENCE,
        max_card_chars=wen.MAX_CARD_CHARS,
        emit_refractory_hours=72.0,
        noop_refractory_hours=18.0,
        patch_max_nodes=wen.DEFAULT_PATCH_MAX_NODES,
        patch_max_chars=wen.DEFAULT_PATCH_MAX_CHARS,
        require_cjk=True,
        banned_cliches=list(wen.BANNED_CLICHES),
        system_prompt=wen.build_system_prompt(lang if lang in VALID_LANGS else "en"),
        notes=(
            "Roams active memome hotspots (epistemic #memes, essays, recent substantive prompts) "
            "and raises compact snippets of classical Chinese philosophy and character paleography, "
            "honoring Productive Wisdom Boundaries and avoiding clichés."
        ),
    )


def render_gene_markdown(spec: CrawlerGeneSpec) -> str:
    """Render a declarative crawler gene as a human-readable Markdown node body."""
    payload = json.dumps(spec.to_dict(), ensure_ascii=False, indent=2)
    lines = [
        f"# Crawler Gene: {spec.display_name}",
        "",
        f"- **Species:** `{spec.species}`",
        f"- **Predicate:** `{spec.predicate}` (`{spec.finding_kind}`)",
        f"- **Focus / Stratum Cycle:** `{spec.focus}` / `{', '.join(spec.stratum_cycle)}`",
        f"- **Defaults:** `steps={spec.default_steps}`, `walk_hops={spec.walk_hops}`, `beta={spec.beta}`, `lang={spec.lang}`",
    ]
    if spec.notes:
        lines.extend(["", spec.notes.strip()])
    lines.extend(["", "```stet-crawler-gene", payload, "```", ""])
    return "\n".join(lines)


def _clamp_int(val: Any, lo: int, hi: int, default: int) -> int:
    try:
        n = int(val)
    except (TypeError, ValueError):
        return default
    return max(lo, min(hi, n))


def _clamp_float(val: Any, lo: float, hi: float, default: float) -> float:
    try:
        x = float(val)
    except (TypeError, ValueError):
        return default
    if not math.isfinite(x):
        return default
    return max(lo, min(hi, x))


def extract_gene_json_from_content(content: str) -> Optional[Dict[str, Any]]:
    """Extract the canonical trailing `stet-crawler-gene` JSON block (or pure JSON object)."""
    text = content.strip()
    matches = list(FENCED_GENE_RE.finditer(text))
    m = matches[-1] if matches else None
    raw = m.group(1).strip() if m else text
    if not raw.startswith("{"):
        return None
    try:
        obj = json.loads(raw)
    except json.JSONDecodeError:
        return None
    return obj if isinstance(obj, dict) else None


def parse_and_validate_gene(raw: Dict[str, Any]) -> Tuple[Optional[CrawlerGeneSpec], Optional[str]]:
    """
    Strictly validate and clamp a declarative `stet.crawler.gene.v1` specification.
    Rejects forbidden keys (e.g. executable code or LLM endpoint overrides), invalid species,
    or unsafe predicates.
    """
    if not isinstance(raw, dict):
        return None, "gene payload must be a JSON object"

    # Security: never allow a gene node to inject code or redirect LLM traffic to external URLs
    forbidden_keys = {"code", "source", "exec", "command", "shell", "endpoint", "api_key", "api_key_env", "url"}
    present_forbidden = sorted(forbidden_keys & set(raw.keys()))
    if present_forbidden:
        return None, f"forbidden gene key(s): {', '.join(present_forbidden)}"

    schema = str(raw.get("schema", "")).strip()
    if schema != GENE_SCHEMA:
        return None, f"unsupported gene schema `{schema}` (expected `{GENE_SCHEMA}`)"

    species = str(raw.get("species", "")).strip().lower()
    if not SPECIES_RE.match(species):
        return None, f"invalid species `{species}`"

    predicate = str(raw.get("predicate", "")).strip()
    if not PREDICATE_RE.match(predicate):
        return None, f"predicate `{predicate}` must be a lowercase namespaced associative predicate `ns:name`"

    finding_kind = str(raw.get("finding_kind", species)).strip().lower()
    if not SPECIES_RE.match(finding_kind):
        return None, f"invalid finding_kind `{finding_kind}`"

    display_name = wen.collapse_ws(str(raw.get("display_name", species)))[:120] or species
    focus = str(raw.get("focus", "all")).strip().lower()
    if focus not in VALID_FOCUS:
        return None, f"invalid focus `{focus}`"

    raw_cycle = raw.get("stratum_cycle")
    if isinstance(raw_cycle, list) and raw_cycle:
        cycle = [str(s).strip().lower() for s in raw_cycle[:12] if str(s).strip().lower() in VALID_STRATA]
        if not cycle:
            return None, "stratum_cycle must contain at least one of meme|essay|prompt"
    else:
        cycle = ["meme", "essay", "prompt"]

    lang = str(raw.get("lang", "en")).strip().lower()
    if lang not in VALID_LANGS:
        lang = "en"

    system_prompt = str(raw.get("system_prompt", "")).strip()
    if not system_prompt or len(system_prompt) > 8000:
        return None, "system_prompt must be 1..=8000 characters"

    raw_cliches = raw.get("banned_cliches")
    cliches: List[str] = []
    if isinstance(raw_cliches, list):
        for item in raw_cliches[:64]:
            s = wen.collapse_ws(str(item))
            if s:
                cliches.append(s[:160])

    notes = str(raw.get("notes", "")).strip()[:1000]

    return (
        CrawlerGeneSpec(
            schema=GENE_SCHEMA,
            species=species,
            display_name=display_name,
            predicate=predicate,
            finding_kind=finding_kind,
            focus=focus,
            stratum_cycle=cycle,
            default_steps=_clamp_int(raw.get("default_steps", 4), 1, 12, 4),
            walk_hops=_clamp_int(raw.get("walk_hops", 1), 0, 4, 1),
            beta=round(_clamp_float(raw.get("beta", 1.35), 0.1, 5.0, 1.35), 3),
            lang=lang,
            min_salience=round(_clamp_float(raw.get("min_salience", 0.55), 0.10, 0.99, 0.55), 3),
            max_card_chars=_clamp_int(raw.get("max_card_chars", 960), 160, 1600, 960),
            emit_refractory_hours=round(_clamp_float(raw.get("emit_refractory_hours", 72.0), 1.0, 720.0, 72.0), 2),
            noop_refractory_hours=round(_clamp_float(raw.get("noop_refractory_hours", 18.0), 0.5, 720.0, 18.0), 2),
            patch_max_nodes=_clamp_int(raw.get("patch_max_nodes", 12), 1, 24, 12),
            patch_max_chars=_clamp_int(raw.get("patch_max_chars", 6000), 500, 12000, 6000),
            require_cjk=bool(raw.get("require_cjk", True)),
            banned_cliches=cliches,
            system_prompt=system_prompt,
            notes=notes,
        ),
        None,
    )


# ---- Gene Discovery, Trust Gate, & Bi-Temporal Lineage Resolution --------------------------


@dataclass
class DiscoveredGene:
    node_id: str
    species: str
    spec: Optional[CrawlerGeneSpec]
    parse_error: Optional[str]
    trust_status: str  # "trusted_root" | "quarantined_bot" | "quarantined_peer"
    author_pubkey: str
    author_role: str
    visibility: str
    created_at: int
    superseded_by: Optional[str] = None
    lineage_ancestors: List[str] = field(default_factory=list)
    epigenetic_affinity: float = 1.0
    regulated_state: str = "active"  # "active" | "silenced" | "superseded" | "quarantined" | "invalid"
    effective_steps: int = 0
    is_active_terminal: bool = False


def is_candidate_gene_node(
    node: Dict[str, Any],
    tagged_as_gene_ids: Set[str],
) -> bool:
    nid = str(node.get("id", ""))
    meta = wen.parse_json_obj(node.get("meta_json"))
    if meta.get("stet_role") == GENE_ROLE:
        return True
    if nid in tagged_as_gene_ids:
        return True
    content = str(node.get("content", ""))
    if "```stet-crawler-gene" in content:
        return True
    return False


def discover_crawler_genes(
    graph: wen.MemomeGraph,
    root_pubkey: str,
) -> List[DiscoveredGene]:
    """
    Discover all crawler gene nodes in `graph`, enforce cryptographic root-key trust,
    resolve human-`canon` `supersedes` chains to terminal active editions, and apply
    epigenetic transcriptional regulation on each gene node itself.
    """
    # Find `#crawler-gene` meme hub(s) and nodes tagged with them
    gene_meme_ids: Set[str] = {
        nid
        for nid, n in graph.nodes.items()
        if n.get("kind") == "meme" and wen.collapse_ws(str(n.get("content", ""))).lower().lstrip("#") == GENE_MEME_LABEL
    }
    tagged_as_gene_ids: Set[str] = set()
    for a in graph.arrows:
        if a.get("type") == "tagged_with" and str(a.get("target_id", "")) in gene_meme_ids:
            tagged_as_gene_ids.add(str(a.get("source_id", "")))

    discovered_by_id: Dict[str, DiscoveredGene] = {}
    for nid, n in graph.nodes.items():
        if not is_candidate_gene_node(n, tagged_as_gene_ids):
            continue
        author_pk = str(n.get("author_pubkey", ""))
        author_role = str(n.get("author_role", ""))
        if author_role == "bot":
            trust = "quarantined_bot"
        elif author_pk == root_pubkey and author_role == "human":
            trust = "trusted_root"
        else:
            trust = "quarantined_peer"

        raw_obj = extract_gene_json_from_content(str(n.get("content", "")))
        if raw_obj is None:
            spec, err = None, "missing or invalid `stet-crawler-gene` JSON block"
        else:
            spec, err = parse_and_validate_gene(raw_obj)

        meta = wen.parse_json_obj(n.get("meta_json"))
        species = spec.species if spec else str(meta.get("crawler_species", "unknown"))
        sp_graph = wen.graph_for_species(graph, species) if graph.all_flags else graph
        aff = wen.effective_affinity(sp_graph, nid)

        discovered_by_id[nid] = DiscoveredGene(
            node_id=nid,
            species=species,
            spec=spec,
            parse_error=err,
            trust_status=trust,
            author_pubkey=author_pk,
            author_role=author_role,
            visibility=str(n.get("visibility", "")),
            created_at=int(n.get("created_at") or 0),
            epigenetic_affinity=round(aff, 3),
        )

    # Build trusted-only `supersedes` graph: ONLY `status == "canon"` arrows authored by `root_pubkey`
    # between two valid `trusted_root` gene nodes! Bots/peers can NEVER supersede a human gene.
    trusted_valid_ids = {
        nid
        for nid, g in discovered_by_id.items()
        if g.trust_status == "trusted_root" and g.spec is not None
    }
    replaced_by: Dict[str, str] = {}  # old_id -> newer_id
    supersedes_targets: Dict[str, List[str]] = defaultdict(list)  # newer_id -> [old_id, ...]

    supersedes_arrows = [
        a
        for a in graph.arrows
        if a.get("role") == "associative"
        and a.get("type") == "supersedes"
        and a.get("status") == "canon"
        and str(a.get("author_pubkey", "")) == root_pubkey
        and str(a.get("source_id", "")) in trusted_valid_ids
        and str(a.get("target_id", "")) in trusted_valid_ids
        and str(a.get("source_id", "")) != str(a.get("target_id", ""))
    ]
    # Sort newest first so deterministic if multiple edges exist
    supersedes_arrows.sort(key=lambda a: (int(a.get("created_at") or 0), str(a.get("id", ""))), reverse=True)
    for a in supersedes_arrows:
        newer = str(a["source_id"])
        older = str(a["target_id"])
        if older not in replaced_by:
            replaced_by[older] = newer
        if older not in supersedes_targets[newer]:
            supersedes_targets[newer].append(older)

    def collect_ancestors(start_id: str) -> List[str]:
        anc: List[str] = []
        seen = {start_id}
        stack = list(supersedes_targets.get(start_id, []))
        while stack:
            cur = stack.pop(0)
            if cur in seen:
                continue
            seen.add(cur)
            anc.append(cur)
            for nxt in supersedes_targets.get(cur, []):
                if nxt not in seen:
                    stack.append(nxt)
        return anc

    # Annotate superseded status, lineage, and epigenetic regulation
    terminals_by_species: Dict[str, List[DiscoveredGene]] = defaultdict(list)
    for nid, dg in discovered_by_id.items():
        if dg.trust_status != "trusted_root":
            dg.regulated_state = "quarantined"
            dg.effective_steps = 0
            continue
        if dg.spec is None:
            dg.regulated_state = "invalid"
            dg.effective_steps = 0
            continue
        dg.lineage_ancestors = collect_ancestors(nid)
        if nid in replaced_by:
            dg.superseded_by = replaced_by[nid]
            dg.regulated_state = "superseded"
            dg.effective_steps = 0
            continue
        terminals_by_species[dg.species].append(dg)

    # For each species, pick the winning terminal (newest created_at if forked)
    for sp, cands in terminals_by_species.items():
        cands.sort(key=lambda g: (g.created_at, g.node_id), reverse=True)
        winner = cands[0]
        winner.is_active_terminal = True
        assert winner.spec is not None
        if winner.epigenetic_affinity <= 0.0:
            winner.regulated_state = "silenced"
            winner.effective_steps = 0
        else:
            winner.regulated_state = "active"
            scaled = int(round(winner.spec.default_steps * math.sqrt(winner.epigenetic_affinity)))
            winner.effective_steps = max(1, min(12, scaled))
        for older_fork in cands[1:]:
            older_fork.regulated_state = "superseded"
            older_fork.superseded_by = winner.node_id
            older_fork.effective_steps = 0

    out = list(discovered_by_id.values())
    out.sort(key=lambda g: (not g.is_active_terminal, g.species, -g.created_at, g.node_id))
    return out


# ---- Fast vs. Full Memome Gene Loading & Planting ------------------------------------------


def fetch_gene_graph_fast(
    client: wen.StetSocketClient,
    state: wen.WenStateStore,
    now: int,
) -> wen.MemomeGraph:
    """
    Fast discovery of crawler gene nodes via targeted `search_field` + bounded incident-arrow
    hydration (`get_readable_nodes_by_ids` with fallback to `get_nodes_by_ids` / `get_node_subgraph`).
    Preserves both `#crawler-gene` `tagged_with` discovery (including pure-JSON tagged nodes) and
    `supersedes` lineage arrows between co-discovered gene editions.
    """
    flags = state.local_flags(now) + wen.load_daemon_flags(client, now, species=None)
    raw_nodes: Dict[str, Dict[str, Any]] = {}
    raw_arrows: Dict[str, Dict[str, Any]] = {}
    hub_ids: Set[str] = set()
    frontier: List[str] = []
    seen_frontier: Set[str] = set()

    def _is_gene_hub(node_obj: Dict[str, Any]) -> bool:
        return (
            node_obj.get("kind") == "meme"
            and wen.collapse_ws(str(node_obj.get("content", ""))).lower().lstrip("#") == GENE_MEME_LABEL
        )

    def _enqueue(nid: str) -> None:
        if nid and nid not in seen_frontier:
            seen_frontier.add(nid)
            frontier.append(nid)

    search_queries: List[Dict[str, Any]] = [
        {"query": GENE_MEME_LABEL, "kinds": ["meme"], "limit": 10, "min_score": 0.01},
        {"query": "stet-crawler-gene", "limit": 25, "min_score": 0.05},
        {"query": GENE_SCHEMA, "limit": 25, "min_score": 0.05},
    ]
    for params in search_queries:
        sr = client.try_call("search_field", params)
        if not isinstance(sr, dict):
            continue
        for item in sr.get("items") or []:
            node_obj = item.get("node") if isinstance(item, dict) else None
            if not isinstance(node_obj, dict) or not node_obj.get("id"):
                continue
            nid = str(node_obj["id"])
            if _is_gene_hub(node_obj):
                raw_nodes[nid] = node_obj
                hub_ids.add(nid)
                _enqueue(nid)
            elif is_candidate_gene_node(node_obj, set()):
                raw_nodes[nid] = node_obj
                _enqueue(nid)

    def _hydrate_batch(batch: List[str]) -> bool:
        res = client.try_call("get_readable_nodes_by_ids", {"ids": batch, "include_arrows": True})
        if not isinstance(res, dict):
            res = client.try_call("get_nodes_by_ids", {"ids": batch, "include_arrows": True})
        if isinstance(res, dict):
            vis_map = res.get("effective_visibility_by_id")
            if not isinstance(vis_map, dict):
                vis_map = {}
            blocked_ids = {k for k, v in vis_map.items() if v == "vault_only"}
            for nobj in res.get("nodes") or []:
                if isinstance(nobj, dict) and nobj.get("id"):
                    nid = str(nobj["id"])
                    if nid in blocked_ids:
                        continue
                    raw_nodes[nid] = nobj
                    if _is_gene_hub(nobj):
                        hub_ids.add(nid)
            for aobj in res.get("arrows") or []:
                if isinstance(aobj, dict) and aobj.get("id"):
                    src = str(aobj.get("source_id", ""))
                    dst = str(aobj.get("target_id", ""))
                    if src in blocked_ids or dst in blocked_ids:
                        continue
                    raw_arrows[str(aobj["id"])] = aobj
            return True
        # Fallback for older daemons: hydrate incident arrows per ID via `get_node_subgraph`
        any_ok = False
        for nid in batch:
            sub = client.try_call("get_node_subgraph", {"content_node_id": nid})
            if not isinstance(sub, dict):
                continue
            any_ok = True
            nobj = sub.get("node")
            if isinstance(nobj, dict) and nobj.get("id"):
                snid = str(nobj["id"])
                raw_nodes[snid] = nobj
                if _is_gene_hub(nobj):
                    hub_ids.add(snid)
            for sa in sub.get("arrows") or []:
                aobj = sa.get("arrow") if isinstance(sa, dict) and isinstance(sa.get("arrow"), dict) else sa
                if isinstance(aobj, dict) and aobj.get("id"):
                    raw_arrows[str(aobj["id"])] = aobj
        return any_ok

    hydrated: Set[str] = set()
    for _hop in range(4):
        pending = [nid for nid in frontier if nid not in hydrated]
        if not pending:
            break
        frontier = []
        for idx in range(0, len(pending), 50):
            batch = pending[idx : idx + 50]
            _hydrate_batch(batch)
            hydrated.update(batch)

        # Follow newly discovered `#crawler-gene`-tagged nodes and `supersedes` lineage endpoints.
        tagged_as_gene_ids: Set[str] = set()
        for a in raw_arrows.values():
            if a.get("status") == "pruned" or a.get("valid_until") is not None:
                continue
            src = str(a.get("source_id", ""))
            dst = str(a.get("target_id", ""))
            atype = str(a.get("type", ""))
            if atype == "tagged_with" and dst in hub_ids and src:
                tagged_as_gene_ids.add(src)
                if src not in hydrated:
                    _enqueue(src)
            elif atype == "tagged_with" and src in hydrated and dst in raw_nodes and _is_gene_hub(raw_nodes[dst]):
                hub_ids.add(dst)
                if dst not in hydrated:
                    _enqueue(dst)
            elif atype == "supersedes" and (src in hydrated or dst in hydrated):
                if src and src not in hydrated:
                    _enqueue(src)
                if dst and dst not in hydrated:
                    _enqueue(dst)

        for nid, nobj in raw_nodes.items():
            if nid not in hydrated and is_candidate_gene_node(nobj, tagged_as_gene_ids):
                _enqueue(nid)

    return wen.build_memome_graph(list(raw_nodes.values()), list(raw_arrows.values()), flags, now)


def plant_crawler_gene(
    client: wen.StetSocketClient,
    spec: CrawlerGeneSpec,
    *,
    visibility: str = "staged",
    supersedes_id: Optional[str] = None,
    reason: Optional[str] = None,
) -> Dict[str, Any]:
    """
    Plant a human-root-signed immutable declarative crawler gene into Stet,
    tag it `#crawler-gene` (`canon`), and optionally wire a `canon` `supersedes` arrow.
    """
    if visibility not in ("staged", "public"):
        raise ValueError("gene visibility must be `staged` or `public`")

    body = render_gene_markdown(spec)
    node = client.call(
        "create_node",
        {
            "content": body,
            "kind": "block",
            "visibility": visibility,
            "meta": {
                "stet_role": GENE_ROLE,
                "crawler_gene_schema": GENE_SCHEMA,
                "crawler_species": spec.species,
                "crawler_predicate": spec.predicate,
                "exclude_from_taste": True,
            },
        },
    )
    gene_node_id = str(node["id"])

    meme_out = client.call(
        "ensure_meme",
        {
            "label": GENE_MEME_LABEL,
            "by_human": True,
            "formula": "declarative memome crawler gene actuated by the Stet ribosome harness",
        },
    )
    meme_id = str(meme_out["node"]["id"])

    tag_arrow = client.call(
        "create_arrow",
        {
            "source_id": gene_node_id,
            "target_id": meme_id,
            "role": "associative",
            "type": "tagged_with",
            "rationale": f"register declarative crawler gene `{spec.species}`",
        },
    )

    supersedes_arrow = None
    if supersedes_id:
        supersedes_arrow = client.call(
            "create_arrow",
            {
                "source_id": gene_node_id,
                "target_id": supersedes_id,
                "role": "associative",
                "type": "supersedes",
                "rationale": reason or f"evolve crawler gene `{spec.species}`",
            },
        )

    return {
        "gene_node_id": gene_node_id,
        "species": spec.species,
        "visibility": visibility,
        "crawler_gene_meme_id": meme_id,
        "tag_arrow_id": str(tag_arrow.get("id", "")),
        "supersedes_node_id": supersedes_id,
        "supersedes_arrow_id": str(supersedes_arrow.get("id", "")) if isinstance(supersedes_arrow, dict) else None,
    }


def actuate_gene(
    dg: DiscoveredGene,
    graph: wen.MemomeGraph,
    state_dir: Path,
    llm_call: Callable[[str, str], str],
    model_name: str,
    *,
    steps_override: Optional[int] = None,
    topic_seeds: Optional[List[str]] = None,
    emit: bool = False,
    update_cooldowns: bool = False,
    seed: Optional[int] = None,
    client: Optional[wen.StetSocketClient] = None,
) -> Dict[str, Any]:
    """Actuate one trusted, validated, non-silenced declarative crawler gene."""
    if dg.trust_status != "trusted_root":
        raise PermissionError(f"refusing to actuate untrusted gene {dg.node_id} ({dg.trust_status})")
    if dg.spec is None:
        raise ValueError(f"gene {dg.node_id} failed validation: {dg.parse_error}")
    if dg.regulated_state == "silenced":
        return {
            "species": dg.species,
            "gene_node_id": dg.node_id,
            "status": "silenced",
            "reason": "gene node is hard-inhibited by human epigenetic flag",
            "gene_lineage_depth": len(dg.lineage_ancestors) + 1,
            "gene_epigenetic_affinity": dg.epigenetic_affinity,
            "gene_trust_status": dg.trust_status,
            "results": [],
        }

    if emit and client is not None:
        unread = wen.check_species_inbox_unread(client, dg.species)
        if unread is not None and unread >= wen.MAX_UNREAD_PER_SPECIES:
            return {
                "species": dg.species,
                "gene_node_id": dg.node_id,
                "status": "paused_inbox_full",
                "paused_inbox_full": True,
                "inbox_unread": unread,
                "inbox_cap": wen.MAX_UNREAD_PER_SPECIES,
                "reason": (
                    f"inbox full ({unread}/{wen.MAX_UNREAD_PER_SPECIES} unread for species `{dg.species}`); "
                    "triage in DSH Stet › Memome or `stet drone list`"
                ),
                "gene_lineage_depth": len(dg.lineage_ancestors) + 1,
                "gene_epigenetic_affinity": dg.epigenetic_affinity,
                "gene_trust_status": dg.trust_status,
                "results": [],
            }

    spec = dg.spec
    steps = max(1, min(12, steps_override)) if steps_override is not None else max(1, dg.effective_steps)
    state = wen.WenStateStore(state_dir, species=spec.species)
    species_graph = wen.graph_for_species(
        graph,
        spec.species,
        extra_flags=state.local_flags(wen.now_ms()),
    )

    report = wen.run_crawl(
        graph=species_graph,
        state=state,
        llm_call=llm_call,
        model_name=model_name,
        steps=steps,
        focus=spec.focus,
        walk_hops=spec.walk_hops,
        beta=spec.beta,
        seed=seed,
        topic_seeds=topic_seeds,
        emit=emit,
        update_cooldowns=update_cooldowns,
        client=client if emit else None,
        patch_max_nodes=spec.patch_max_nodes,
        patch_max_chars=spec.patch_max_chars,
        lang=spec.lang,
        species=spec.species,
        predicate=spec.predicate,
        finding_kind=spec.finding_kind,
        gene_node_id=dg.node_id,
        system_prompt_override=spec.system_prompt,
        stratum_cycle_override=spec.stratum_cycle,
        require_cjk=spec.require_cjk,
        min_salience=spec.min_salience,
        max_card_chars=spec.max_card_chars,
        banned_cliches=spec.banned_cliches,
        emit_refractory_ms=int(spec.emit_refractory_hours * 3600 * 1000),
        noop_refractory_ms=int(spec.noop_refractory_hours * 3600 * 1000),
    )
    report["gene_lineage_depth"] = len(dg.lineage_ancestors) + 1
    report["gene_epigenetic_affinity"] = dg.epigenetic_affinity
    report["gene_trust_status"] = dg.trust_status
    return report


# ---- CLI -----------------------------------------------------------------------------------


def print_genes_pretty(genes: Sequence[DiscoveredGene], show_all: bool) -> None:
    visible = [g for g in genes if show_all or g.is_active_terminal or g.trust_status != "trusted_root"]
    if not visible:
        print("No declarative crawler genes found in memome. Plant one with `harness.py plant --species wen`.")
        return
    print(f"Discovered {len(genes)} crawler gene node(s) in memome:\n")
    for g in visible:
        tag = f"{g.regulated_state.upper()}"
        if g.is_active_terminal:
            tag = f"ACTIVE/{g.regulated_state}"
        print(
            f"- [{tag}] species={g.species} node={g.node_id[:12]} "
            f"trust={g.trust_status} vis={g.visibility} epi={g.epigenetic_affinity:.2f} "
            f"steps={g.effective_steps} lineage={len(g.lineage_ancestors) + 1}gen"
        )
        if g.spec:
            print(
                f"    {g.spec.display_name} | pred={g.spec.predicate} "
                f"focus={g.spec.focus} hops={g.spec.walk_hops} lang={g.spec.lang}"
            )
        if g.parse_error:
            print(f"    parse_error: {g.parse_error}")
        if g.superseded_by:
            print(f"    superseded_by: {g.superseded_by[:12]}")


def build_arg_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="harness",
        description="Stet Memome Ribosome — plant, evolve, inspect, and actuate declarative crawler genes stored in your memome",
    )
    p.add_argument("--socket", type=Path, default=wen.default_socket_path(), help="Path to stet daemon vault.sock")
    p.add_argument("--state-dir", type=Path, default=wen.default_state_dir(), help="State dir for cooldowns & local flags")
    p.add_argument("--json", action="store_true", help="Emit machine-readable JSON")

    sub = p.add_subparsers(dest="cmd", required=True)

    p_genes = sub.add_parser("genes", help="Discover and audit crawler genes living in your memome")
    p_genes.add_argument("--all-versions", action="store_true", help="Include superseded historical gene versions")
    p_genes.add_argument("--full-scan", action="store_true", help="Scan bounded console field_state instead of fast search_field lookup")

    p_plant = sub.add_parser("plant", help="Plant a human-signed declarative crawler gene node into your memome")
    p_plant.add_argument("--species", type=str, default="wen", help="Built-in template species (default: wen)")
    p_plant.add_argument("--file", type=Path, default=None, help="Path to a custom JSON `stet.crawler.gene.v1` file")
    p_plant.add_argument("--lang", choices=["en", "zh"], default="en")
    p_plant.add_argument("--visibility", choices=["staged", "public"], default="staged")
    p_plant.add_argument("--supersedes", type=str, default=None, help="Explicit prior gene node ID to supersede")
    p_plant.add_argument("--reason", type=str, default=None)

    p_evo = sub.add_parser("evolve", help="Create a new immutable edition superseding a species's active gene")
    p_evo.add_argument("species", type=str, help="Species name to evolve (e.g. wen)")
    p_evo.add_argument("--patch-json", type=str, default=None, help="JSON object of fields to override on current gene")
    p_evo.add_argument("--file", type=Path, default=None, help="Replacement full JSON gene spec file")
    p_evo.add_argument("--visibility", choices=["staged", "public"], default="staged")
    p_evo.add_argument("--reason", type=str, default="evolve crawler gene")

    p_act = sub.add_parser("actuate", help="Read active trusted crawler gene(s) from the memome and execute them")
    p_act.add_argument("--species", type=str, default=None, help="Actuate only this species (default: all active)")
    p_act.add_argument("--steps", type=int, default=None, help="Override step count (clamped 1..=12)")
    p_act.add_argument("--topic", type=str, default=None, help="Fast topic-focused walk via search_field + walk_arrows")
    p_act.add_argument("--seed", type=int, default=None)
    p_act.add_argument("--emit", action="store_true", help="Anchor accepted snippets + compiles_from gene provenance into Stet")
    p_act.add_argument("--update-cooldowns", action="store_true")
    p_act.add_argument("--endpoint", type=str, default=None)
    p_act.add_argument("--model", type=str, default=None)
    p_act.add_argument("--api-key-env", type=str, default=None)
    p_act.add_argument("--mock", action="store_true", help="Offline deterministic glossator")

    return p


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = build_arg_parser().parse_args(argv)
    if not args.socket.exists():
        print(f"error: stet daemon socket not found at {args.socket}", file=sys.stderr)
        return 2

    client = wen.StetSocketClient(args.socket)
    health = client.call("health")
    root_pubkey = str(health.get("root_pubkey", ""))
    if not root_pubkey:
        print("error: daemon health did not return root_pubkey", file=sys.stderr)
        return 2
    now = wen.now_ms()
    default_state = wen.WenStateStore(args.state_dir)

    if args.cmd == "genes":
        if args.full_scan:
            graph, _ = wen.fetch_graph_from_daemon(
                client, default_state, now, topic=None, load_all_species_flags=True
            )
        else:
            graph = fetch_gene_graph_fast(client, default_state, now)
        genes = discover_crawler_genes(graph, root_pubkey)
        if args.json:
            print(
                json.dumps(
                    [
                        {
                            "node_id": g.node_id,
                            "species": g.species,
                            "trust_status": g.trust_status,
                            "regulated_state": g.regulated_state,
                            "is_active_terminal": g.is_active_terminal,
                            "epigenetic_affinity": g.epigenetic_affinity,
                            "effective_steps": g.effective_steps,
                            "superseded_by": g.superseded_by,
                            "lineage_ancestors": g.lineage_ancestors,
                            "parse_error": g.parse_error,
                            "spec": g.spec.to_dict() if g.spec else None,
                        }
                        for g in genes
                    ],
                    ensure_ascii=False,
                    indent=2,
                )
            )
        else:
            print_genes_pretty(genes, show_all=args.all_versions)
        return 0

    if args.cmd == "plant":
        if args.file:
            raw_obj = json.loads(args.file.read_text(encoding="utf-8"))
            spec, err = parse_and_validate_gene(raw_obj)
            if spec is None:
                print(f"error: invalid gene file: {err}", file=sys.stderr)
                return 2
        elif args.species == "wen":
            spec = default_wen_gene_spec(lang=args.lang)
        else:
            print(f"error: unknown built-in species `{args.species}` (pass --file for custom species)", file=sys.stderr)
            return 2

        outcome = plant_crawler_gene(
            client,
            spec,
            visibility=args.visibility,
            supersedes_id=args.supersedes,
            reason=args.reason,
        )
        if args.json:
            print(json.dumps(outcome, ensure_ascii=False, indent=2))
        else:
            print(
                f"Planted crawler gene `{outcome['species']}` in memome!\n"
                f"  gene_node_id: {outcome['gene_node_id']}\n"
                f"  visibility:   {outcome['visibility']}\n"
                f"  tagged_with:  #crawler-gene ({outcome['crawler_gene_meme_id'][:12]})\n"
                + (
                    f"  supersedes:   {outcome['supersedes_node_id'][:12]} (arrow {outcome['supersedes_arrow_id'][:12]})\n"
                    if outcome.get("supersedes_node_id")
                    else ""
                )
            )
        return 0

    if args.cmd == "evolve":
        gene_graph = fetch_gene_graph_fast(client, default_state, now)
        genes = discover_crawler_genes(gene_graph, root_pubkey)
        active = next(
            (g for g in genes if g.is_active_terminal and g.species == args.species.strip().lower() and g.spec),
            None,
        )
        if active is None or active.spec is None:
            print(f"error: no active root-signed gene found for species `{args.species}`", file=sys.stderr)
            return 2
        merged = active.spec.to_dict()
        if args.file:
            merged = json.loads(args.file.read_text(encoding="utf-8"))
        elif args.patch_json:
            patch_obj = json.loads(args.patch_json)
            if not isinstance(patch_obj, dict):
                print("error: --patch-json must be a JSON object", file=sys.stderr)
                return 2
            merged.update(patch_obj)
            # Re-sync prompt language if lang changed without explicit system_prompt patch
            if "lang" in patch_obj and "system_prompt" not in patch_obj and merged.get("species") == "wen":
                merged["system_prompt"] = wen.build_system_prompt(str(patch_obj["lang"]))
        else:
            print("error: provide --patch-json or --file to evolve the gene", file=sys.stderr)
            return 2

        new_spec, err = parse_and_validate_gene(merged)
        if new_spec is None:
            print(f"error: evolved gene failed validation: {err}", file=sys.stderr)
            return 2
        outcome = plant_crawler_gene(
            client,
            new_spec,
            visibility=args.visibility,
            supersedes_id=active.node_id,
            reason=args.reason,
        )
        if args.json:
            print(json.dumps(outcome, ensure_ascii=False, indent=2))
        else:
            print(
                f"Evolved crawler gene `{new_spec.species}`!\n"
                f"  new_gene_id: {outcome['gene_node_id']}\n"
                f"  supersedes:  {active.node_id}\n"
                f"  arrow_id:    {outcome['supersedes_arrow_id']}"
            )
        return 0

    if args.cmd == "actuate":
        # Always discover crawler genes via fast search_field + walk_arrows so bounded crawl graphs
        # never crowd out root-signed `#crawler-gene` nodes on large vaults.
        gene_graph = fetch_gene_graph_fast(client, default_state, now)
        crawl_graph, topic_seeds = wen.fetch_graph_from_daemon(
            client, default_state, now, topic=args.topic, load_all_species_flags=True
        )

        genes = discover_crawler_genes(gene_graph, root_pubkey)
        target_genes = [g for g in genes if g.is_active_terminal and g.trust_status == "trusted_root" and g.spec]
        if args.species:
            sp_want = args.species.strip().lower()
            target_genes = [g for g in target_genes if g.species == sp_want]

        if not target_genes:
            print(
                "No active root-signed crawler genes matched. Plant one first with `harness.py plant --species wen`.",
                file=sys.stderr,
            )
            return 1

        if args.mock:
            model_name = "mock-ribosome"

            def _llm(_sys: str, user: str) -> str:
                title_line = user.splitlines()[0] if user else "anchor"
                return wen.mock_llm_reply(
                    wen.ReceptivePatch(
                        anchor_id="mock",
                        anchor_kind="meme",
                        anchor_title=title_line,
                        anchor_text=user[:200],
                        walk_path=[],
                        essay_context=None,
                        linked_memes=[],
                        typed_relations=[],
                        neighbor_excerpts=[],
                        boundary_insulators=[],
                        total_chars=len(user),
                        evidence_hash="mock",
                    )
                )

        else:
            ep = wen.resolve_llm_endpoint(
                client,
                endpoint_override=args.endpoint,
                model_override=args.model,
                api_key_env_override=args.api_key_env,
            )
            if not ep.api_key and not wen.is_verified_loopback_http(ep.endpoint):
                print("error: no API key found for remote LLM endpoint (set DEEPSEEK_API_KEY or pass --mock)", file=sys.stderr)
                return 2
            model_name = ep.model

            def _llm(sys_p: str, usr_p: str) -> str:
                return wen.call_chat_completion(ep, sys_p, usr_p)

        reports = []
        for dg in target_genes:
            rep = actuate_gene(
                dg=dg,
                graph=crawl_graph,
                state_dir=args.state_dir,
                llm_call=_llm,
                model_name=model_name,
                steps_override=args.steps,
                topic_seeds=topic_seeds,
                emit=args.emit,
                update_cooldowns=args.update_cooldowns,
                seed=args.seed,
                client=client if args.emit else None,
            )
            reports.append(rep)

        if args.json:
            print(json.dumps({"actuated_genes": len(reports), "reports": reports}, ensure_ascii=False, indent=2))
        else:
            for rep in reports:
                gid = str(rep.get("gene_node_id", ""))[:12]
                print(
                    f"=== Actuated from memome gene `{rep['species']}` "
                    f"(node {gid}, gen={rep.get('gene_lineage_depth', 1)}, "
                    f"trust={rep.get('gene_trust_status', 'trusted_root')}) ===\n"
                )
                if rep.get("status") == "silenced":
                    print(f"   Silenced: {rep.get('reason')}\n")
                elif rep.get("status") == "paused_inbox_full" or rep.get("paused_inbox_full"):
                    print(f"   Paused: {rep.get('reason')}\n")
                else:
                    wen.print_crawl_pretty(rep)
        return 0

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
