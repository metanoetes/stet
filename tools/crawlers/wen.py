#!/usr/bin/env python3
"""
wen (文) — Stet Subconscious Memome Crawler for Chinese Thought & Characters.

Moves stochastically around your Stet memome — biased toward active hotspots
(epistemic #memes, recurring motifs, major essay blocks, poised tensions, and
recent substantive thinking prompts) while cooling down visited regions via
exponential refractory decay — and raises compact, non-cliché snippets of
classical Chinese philosophy and/or character etymology anchored directly onto
the relevant topic.

Design invariants (aligned with Stet v8 / crates/stet-vault/src/v8/memome.rs):
  1. Fail-closed privacy: never reads, dilates into, transmits, or anchors onto
     `vault_only` nodes (including transitive structural/causal descendants),
     `off_the_record` scratchpads, shredded nodes, or `pruned` nodes.
  2. Immutable human prose: never edits human text or canon edges. Emits only
     bot-signed `proposed` findings (`stet:chinese_gloss`) via native
     `emit_crawler_finding` when the daemon exposes it, falling back cleanly to
     `propose_node` (`model = "stet-crawler-wen"`, `role = "associative"`,
     `type = "stet:chinese_gloss"`).
  3. CTCF-style hub insulation: opaque filename `#meme`s (`YYYY-MM-DD...`),
     stopword/syntax tokens, and unbacked mega-hubs are insulated so Markov
     walks and receptive-field patches never bleed into noise.
  4. Human Epistasis & self-avoiding exploration: human `inhibit` flags always
     dominate automated signals; every visited locus receives exponential
     refractory decay (`t_1/2 = 72h` on emit, `18h` on NO_OP) so `wen` keeps
     wandering across hotspots instead of camping.
  5. Productive Wisdom Boundaries: rejects fortune-cookie platitudes, invented
     folk etymologies, and shallow perennialism; surfaces genuine paleography,
     verified classical passages, and explicit points of divergence.

Zero third-party dependencies (Python 3.9+ stdlib only).
"""

from __future__ import annotations

import argparse
import hashlib
import ipaddress
import json
import math
import os
import random
import re
import socket
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter, defaultdict, deque
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, Dict, Iterable, List, Optional, Sequence, Set, Tuple

SPECIES = "wen"
PRED_CHINESE_GLOSS = "stet:chinese_gloss"
FINDING_KIND_CHINESE_GLOSS = "chinese_gloss"
DEFAULT_MODEL_TAG = "stet-crawler-wen"

# Refractory half-lives (milliseconds)
EMIT_REFRACTORY_HALF_LIFE_MS = 72 * 3600 * 1000
NOOP_REFRACTORY_HALF_LIFE_MS = 18 * 3600 * 1000
HARD_INHIBIT_STRENGTH = 5.0

# Recency half-lives (milliseconds)
RECENCY_FAST_HALF_LIFE_MS = 7 * 24 * 3600 * 1000
RECENCY_SLOW_HALF_LIFE_MS = 30 * 24 * 3600 * 1000

# Default patch & admission bounds
DEFAULT_PATCH_MAX_NODES = 12
DEFAULT_PATCH_MAX_CHARS = 6000
MIN_GLOSS_SALIENCE = 0.55
MAX_CARD_CHARS = 960
RECENT_MEMORY_WINDOW = 40
# Mirrors `stet_vault::v8::MAX_UNREAD_PER_SPECIES` so crawlers pause before calling the LLM.
MAX_UNREAD_PER_SPECIES = 25

# Epistemic arrow types that signal genuine conceptual load-bearing structure
EPISTEMIC_ARROW_TYPES: Set[str] = {
    "supports",
    "contradicts",
    "synthesizes",
    "abstracts",
    "supersedes",
    "stet:entails",
    "stet:premise_of",
    "stet:objection_to",
    "stet:evidences",
    "stet:thesis_of",
    "stet:refines",
}

TENSION_ARROW_TYPES: Set[str] = {
    "contradicts",
    "supersedes",
    "stet:objection_to",
    "rejects",
}

ENDORSE_ARROW_TYPES: Set[str] = {
    "supports",
    "stet:entails",
    "stet:premise_of",
    "stet:evidences",
    "stet:thesis_of",
    "prefers",
}

# Edge conductance multipliers for hotspot Markov walks
WALK_EDGE_WEIGHTS: Dict[str, float] = {
    "stet:entails": 3.2,
    "contradicts": 3.2,
    "stet:objection_to": 3.0,
    "synthesizes": 2.9,
    "abstracts": 2.8,
    "supersedes": 2.7,
    "stet:premise_of": 2.6,
    "supports": 2.3,
    "stet:thesis_of": 2.4,
    "member_of": 2.2,
    "tagged_with": 1.3,
    "contains": 1.1,
}

# Stopwords and technical-syntax tokens that frequently appear as noisy auto-extracted #memes
NOISE_MEME_EXACT: Set[str] = {
    "if",
    "how",
    "why",
    "what",
    "when",
    "where",
    "who",
    "note",
    "notes",
    "same",
    "value",
    "values",
    "object",
    "objects",
    "js",
    "ts",
    "py",
    "rs",
    "sh",
    "md",
    "json",
    "yaml",
    "toml",
    "html",
    "css",
    "sql",
    "port",
    "restart",
    "bracket",
    "brackets",
    "meme",
    "memes",
    "tag",
    "tags",
    "node",
    "nodes",
    "arrow",
    "arrows",
    "todo",
    "fixme",
    "draft",
    "test",
    "tests",
    "file",
    "files",
    "line",
    "lines",
    "code",
    "data",
    "type",
    "types",
    "list",
    "item",
    "items",
    "key",
    "keys",
    "true",
    "false",
    "null",
    "none",
    "err",
    "error",
    "ok",
    "id",
    "ids",
    "url",
    "path",
    "dir",
    "env",
    "cli",
    "api",
    "rpc",
    "http",
    "https",
    "localhost",
    "p pubkey",
    "r relay",
    "r relay-url",
    "g geohash",
    "e event-id",
    "e, event-id",
    "d identifier",
    "a address",
    "t hashtag",
    "crawler-gene",
    "stet-crawler",
}

NOISE_MEME_PREFIXES: Tuple[str, ...] = (
    "p ",
    "r ",
    "e ",
    "e, ",
    "g ",
    "d ",
    "t ",
    "http://",
    "https://",
    "/",
    "./",
    "~/",
)

# Banned fortune-cookie / cliché English or Chinese filler phrases
BANNED_CLICHES: Tuple[str, ...] = (
    "journey of a thousand miles",
    "ancient chinese proverb",
    "ancient wisdom tells us",
    "in chinese philosophy, everything is connected",
    "balance of yin and yang teaches us to find harmony",
    "two sides of the same coin",
    "crisis means both danger and opportunity",
    "weiji means danger and opportunity",
)

CJK_RE = re.compile(r"[\u4e00-\u9fff]")
OPAQUE_DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}\b")
CODE_LINE_RE = re.compile(
    r"^\s*(?:```|import |from |def |class |fn |pub |let |const |var |struct |enum |impl |SELECT |INSERT |UPDATE |CREATE |\$ |cargo |git |npm |pnpm |python|curl |cd |ls |grep |rg |chmod |export )"
)
WORD_RE = re.compile(r"[A-Za-z]{2,}|[\u4e00-\u9fff]+")
FRONTMATTER_RE = re.compile(r"^---\s*\n(.*?)\n---\s*\n?", re.DOTALL)


def now_ms() -> int:
    return int(time.time() * 1000)


def default_socket_path() -> Path:
    env_sock = os.environ.get("STET_IPC_SOCKET", "").strip()
    if env_sock:
        return Path(env_sock).expanduser()
    candidates = [
        Path("~/.stet/vault.sock").expanduser(),
        Path("~/.dsh/profiles/web/stet/vault.sock").expanduser(),
        Path("~/.dsh/stet/vault.sock").expanduser(),
    ]
    for p in candidates:
        if p.exists():
            return p
    return candidates[0]


def default_state_dir() -> Path:
    base = os.environ.get("STET_CRAWLER_STATE_DIR", "").strip()
    if base:
        return Path(base).expanduser()
    return Path("~/.stet/crawlers").expanduser()


def parse_json_obj(raw: Any) -> Dict[str, Any]:
    if isinstance(raw, dict):
        return raw
    if isinstance(raw, str) and raw.strip():
        try:
            val = json.loads(raw)
            return val if isinstance(val, dict) else {}
        except json.JSONDecodeError:
            return {}
    return {}


def collapse_ws(text: str) -> str:
    return " ".join(text.split())


def excerpt(text: str, max_chars: int) -> str:
    c = collapse_ws(text)
    if len(c) <= max_chars:
        return c
    return c[: max_chars - 1].rstrip() + "…"


def extract_title_and_body(content: str) -> Tuple[Optional[str], str]:
    """Extract YAML frontmatter title or leading markdown heading if present."""
    title: Optional[str] = None
    body = content.strip()
    fm = FRONTMATTER_RE.match(body)
    if fm:
        fm_text = fm.group(1)
        m = re.search(r'^title:\s*["\']?(.+?)["\']?\s*$', fm_text, re.MULTILINE)
        if m:
            title = m.group(1).strip()
        body = body[fm.end() :].strip()
    if not title:
        for line in body.splitlines()[:3]:
            s = line.strip()
            if s.startswith("#"):
                cand = s.lstrip("#").strip()
                if cand:
                    title = cand
                    break
    return title, body


def is_opaque_filename_meme(label: str) -> bool:
    """Matches crates/stet-vault/src/v8/routing.rs::is_opaque_filename_meme."""
    s = label.strip()
    return bool(OPAQUE_DATE_RE.match(s))


def is_noise_meme_label(label: str) -> bool:
    s = collapse_ws(label).strip().lower().lstrip("#").strip()
    if not s:
        return True
    if is_opaque_filename_meme(s):
        return True
    if s in NOISE_MEME_EXACT:
        return True
    if any(s.startswith(p) for p in NOISE_MEME_PREFIXES):
        return True
    # Single or 2-character pure ASCII tokens (e.g. "a", "if", "js", "v8")
    if len(s) <= 2 and not CJK_RE.search(s):
        return True
    # Pure punctuation / digits / hashes / hex IDs
    if re.fullmatch(r"[0-9a-f_\-.:/]+", s) and (len(s) >= 8 or s.isdigit()):
        return True
    # Code identifiers (snake_case, file.ext, flags --foo)
    if re.search(r"\.(?:rs|js|mjs|ts|tsx|py|md|json|toml|yml|yaml|sh|db|sock|jsonl)$", s):
        return True
    if s.startswith("--") or "::" in s or "_" in s and " " not in s:
        return True
    return False


def code_ratio(text: str) -> float:
    lines = [ln for ln in text.splitlines() if ln.strip()]
    if not lines:
        return 1.0
    in_fence = False
    code_lines = 0
    for ln in lines:
        s = ln.strip()
        if s.startswith("```"):
            in_fence = not in_fence
            code_lines += 1
            continue
        if in_fence or CODE_LINE_RE.match(ln):
            code_lines += 1
            continue
        # High density of code punctuation
        sym = sum(1 for ch in s if ch in "{}[]();=<>|\\`$")
        if len(s) > 12 and (sym / len(s)) > 0.16:
            code_lines += 1
    return code_lines / len(lines)


def is_substantive_prose(text: str, min_words: int = 12) -> bool:
    _, body = extract_title_and_body(text)
    if not body:
        return False
    if code_ratio(body) > 0.35:
        return False
    # Reject raw JSON/log/traceback snippets
    if body.startswith("{") and body.endswith("}"):
        return False
    if "Traceback (most recent call last)" in body or "Command exited with code" in body:
        return False
    words = WORD_RE.findall(body)
    if len(words) < min_words:
        return False
    unique_ratio = len({w.lower() for w in words}) / max(len(words), 1)
    if len(words) > 25 and unique_ratio < 0.22:
        return False
    return True


def is_substantive_prompt(text: str) -> bool:
    """Filter out operational/coding commands so prompt hotspots are genuine thinking."""
    s = text.strip()
    if len(s) < 50 or len(s) > 3500:
        return False
    if code_ratio(s) > 0.25:
        return False
    low = s.lower()
    # Skip routine coding/git/debug commands
    op_markers = (
        "run cargo",
        "cargo test",
        "git commit",
        "git push",
        "fix the bug",
        "fix this error",
        "stack trace",
        "compile error",
        "npm run",
        "pnpm ",
        "pytest",
        "modal run",
        "docker ",
        "kubectl",
        "refactor ",
        "update_file",
        "edit_file",
        "pull request",
        "merge branch",
        "current state (as of",
        "command exited with code",
        "transcript.jsonl",
    )
    if any(m in low for m in op_markers):
        return False
    # Skip prompts that are mostly file paths or URLs
    if len(re.findall(r"(?:/[\w.\-]+){2,}|https?://\S+", s)) >= 2:
        return False
    words = WORD_RE.findall(s)
    return len(words) >= 10


def token_set(text: str) -> Set[str]:
    return {w.lower() for w in WORD_RE.findall(text) if len(w) >= 3 or CJK_RE.search(w)}


def jaccard(a: Set[str], b: Set[str]) -> float:
    if not a or not b:
        return 0.0
    inter = len(a & b)
    if inter == 0:
        return 0.0
    return inter / len(a | b)


# ---- Stet Unix Socket IPC Client -----------------------------------------------------------


class StetRpcError(RuntimeError):
    def __init__(self, code: str, message: str) -> None:
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message


class StetSocketClient:
    """Zero-dependency newline-delimited JSON-RPC client for `stet daemon` (`vault.sock`)."""

    def __init__(self, socket_path: Path, timeout_sec: float = 120.0) -> None:
        self.socket_path = Path(socket_path)
        self.timeout_sec = timeout_sec
        self._next_id = 1

    def call(self, method: str, params: Optional[Dict[str, Any]] = None) -> Any:
        req_id = self._next_id
        self._next_id += 1
        payload = json.dumps({"id": req_id, "method": method, "params": params or {}}, ensure_ascii=False) + "\n"
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(self.timeout_sec)
        try:
            sock.connect(str(self.socket_path))
            sock.sendall(payload.encode("utf-8"))
            chunks: List[bytes] = []
            while True:
                chunk = sock.recv(1048576)
                if not chunk:
                    break
                chunks.append(chunk)
                if b"\n" in chunk:
                    break
        finally:
            sock.close()
        raw = b"".join(chunks)
        if not raw:
            raise StetRpcError("empty_response", f"daemon closed connection on `{method}`")
        line = raw.split(b"\n", 1)[0].decode("utf-8")
        resp = json.loads(line)
        if not resp.get("ok"):
            err = resp.get("error") or {}
            raise StetRpcError(str(err.get("code", "rpc_error")), str(err.get("message", resp)))
        return resp.get("value")

    def try_call(self, method: str, params: Optional[Dict[str, Any]] = None) -> Optional[Any]:
        try:
            return self.call(method, params)
        except StetRpcError as e:
            if e.code in ("unknown_method", "method_not_found", "invalid_params"):
                return None
            raise


# ---- Epigenetic Flags & Refractory State Store ---------------------------------------------


@dataclass
class LocalFlag:
    target_id: str
    species: str
    polarity: str  # "promote" | "inhibit"
    strength: float
    source: str  # "human" | "crawler" | "system"
    mark_kind: str = "affinity"  # "affinity" | "insulator" | "poised" | "refractory"
    reason: str = ""
    expires_at: Optional[int] = None
    updated_at: int = 0


class WenStateStore:
    """Persists refractory cooldowns, human steering flags, dedup keys, and recent character memory."""

    def __init__(self, state_dir: Path, species: str = SPECIES) -> None:
        self.state_dir = Path(state_dir)
        self.species = species
        self.state_path = self.state_dir / f"{species}_state.json"
        self.flags_path = self.state_dir / f"{species}_flags.json"
        self.log_path = self.state_dir / f"{species}_log.jsonl"
        self.state: Dict[str, Any] = self._load_json(
            self.state_path,
            {
                "version": 1,
                "cooldowns": {},  # target_id -> {"last_at": ms, "half_life_ms": ms, "kind": "emit"|"noop"}
                "emitted_dedup_keys": [],
                "recent_characters": [],
                "recent_sources": [],
                "history": [],
            },
        )
        self.flags_data: Dict[str, Any] = self._load_json(self.flags_path, {"version": 1, "flags": []})

    @staticmethod
    def _load_json(path: Path, default: Dict[str, Any]) -> Dict[str, Any]:
        if not path.exists():
            return json.loads(json.dumps(default))
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                for k, v in default.items():
                    data.setdefault(k, v)
                return data
        except (OSError, json.JSONDecodeError):
            pass
        return json.loads(json.dumps(default))

    def _ensure_state_dir(self) -> None:
        self.state_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
        try:
            os.chmod(self.state_dir, 0o700)
        except OSError:
            pass

    def _atomic_write(self, path: Path, data: Dict[str, Any]) -> None:
        self._ensure_state_dir()
        payload = json.dumps(data, ensure_ascii=False, indent=2) + "\n"
        tmp_path: Optional[str] = None
        try:
            with tempfile.NamedTemporaryFile(
                mode="w",
                encoding="utf-8",
                dir=str(self.state_dir),
                prefix=path.name + ".",
                suffix=".tmp",
                delete=False,
            ) as fh:
                tmp_path = fh.name
                os.chmod(tmp_path, 0o600)
                fh.write(payload)
                fh.flush()
            os.replace(tmp_path, path)
            tmp_path = None
        finally:
            if tmp_path is not None:
                try:
                    os.unlink(tmp_path)
                except OSError:
                    pass

    def save(self) -> None:
        self._atomic_write(self.state_path, self.state)

    def save_flags(self) -> None:
        self._atomic_write(self.flags_path, self.flags_data)

    def append_log(self, record: Dict[str, Any]) -> None:
        self._ensure_state_dir()
        fd = os.open(str(self.log_path), os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
        try:
            os.chmod(self.log_path, 0o600)
            with os.fdopen(fd, "a", encoding="utf-8") as fh:
                fh.write(json.dumps(record, ensure_ascii=False) + "\n")
                fd = -1
        finally:
            if fd >= 0:
                os.close(fd)

    def refractory_factor(self, target_id: str, now: int) -> float:
        entry = self.state.get("cooldowns", {}).get(target_id)
        if not isinstance(entry, dict):
            return 1.0
        last_at = int(entry.get("last_at") or 0)
        half_life = max(int(entry.get("half_life_ms") or NOOP_REFRACTORY_HALF_LIFE_MS), 60_000)
        age = max(0, now - last_at)
        suppression = 0.96 if entry.get("kind") == "emit" else 0.88
        decay = 2.0 ** (-(age / half_life))
        if decay < 0.03:
            return 1.0
        return max(0.04, 1.0 - suppression * decay)

    def record_visit(
        self,
        target_id: str,
        emitted: bool,
        now: int,
        half_life_ms: Optional[int] = None,
    ) -> None:
        default_hl = EMIT_REFRACTORY_HALF_LIFE_MS if emitted else NOOP_REFRACTORY_HALF_LIFE_MS
        self.state.setdefault("cooldowns", {})[target_id] = {
            "last_at": now,
            "half_life_ms": half_life_ms if half_life_ms is not None else default_hl,
            "kind": "emit" if emitted else "noop",
        }

    def has_dedup_key(self, key: str) -> bool:
        return key in self.state.get("emitted_dedup_keys", [])

    def record_emission(
        self,
        dedup_key: str,
        characters: str,
        source: str,
        entry: Dict[str, Any],
    ) -> None:
        keys: List[str] = self.state.setdefault("emitted_dedup_keys", [])
        if dedup_key not in keys:
            keys.append(dedup_key)
            if len(keys) > 500:
                del keys[:-500]
        if characters:
            chars: List[str] = self.state.setdefault("recent_characters", [])
            chars.append(characters)
            if len(chars) > RECENT_MEMORY_WINDOW:
                del chars[:-RECENT_MEMORY_WINDOW]
        if source:
            srcs: List[str] = self.state.setdefault("recent_sources", [])
            srcs.append(source)
            if len(srcs) > RECENT_MEMORY_WINDOW:
                del srcs[:-RECENT_MEMORY_WINDOW]
        hist: List[Dict[str, Any]] = self.state.setdefault("history", [])
        hist.append(entry)
        if len(hist) > 200:
            del hist[:-200]

    def recent_characters(self) -> List[str]:
        return list(self.state.get("recent_characters", []))

    def recent_sources(self) -> List[str]:
        return list(self.state.get("recent_sources", []))

    def local_flags(self, now: int) -> List[LocalFlag]:
        out: List[LocalFlag] = []
        for raw in self.flags_data.get("flags", []):
            if not isinstance(raw, dict):
                continue
            exp = raw.get("expires_at")
            if exp is not None and int(exp) <= now:
                continue
            sp = str(raw.get("species", "*")).lower()
            if sp not in ("*", self.species):
                continue
            out.append(
                LocalFlag(
                    target_id=str(raw.get("target_id", "")),
                    species=sp,
                    polarity=str(raw.get("polarity", "promote")),
                    strength=float(raw.get("strength", 1.0)),
                    source=str(raw.get("source", "human")),
                    mark_kind=str(raw.get("mark_kind", "affinity")),
                    reason=str(raw.get("reason", "")),
                    expires_at=int(exp) if exp is not None else None,
                    updated_at=int(raw.get("updated_at") or 0),
                )
            )
        return out

    def set_human_flag(
        self,
        target_id: str,
        polarity: str,
        strength: float,
        reason: str = "",
        mark_kind: str = "affinity",
        ttl_ms: Optional[int] = None,
    ) -> Dict[str, Any]:
        now = now_ms()
        flags: List[Dict[str, Any]] = self.flags_data.setdefault("flags", [])
        flags = [
            f
            for f in flags
            if not (
                f.get("target_id") == target_id
                and f.get("species") == self.species
                and f.get("source") == "human"
                and f.get("mark_kind", "affinity") == mark_kind
            )
        ]
        row = {
            "target_id": target_id,
            "species": self.species,
            "polarity": polarity,
            "strength": max(0.1, min(10.0, float(strength))),
            "source": "human",
            "mark_kind": mark_kind,
            "reason": reason.strip()[:512],
            "expires_at": (now + ttl_ms) if ttl_ms else None,
            "updated_at": now,
        }
        flags.append(row)
        self.flags_data["flags"] = flags
        self.save_flags()
        return row

    def clear_human_flag(self, target_id: str) -> int:
        flags: List[Dict[str, Any]] = self.flags_data.get("flags", [])
        kept = [f for f in flags if f.get("target_id") != target_id]
        removed = len(flags) - len(kept)
        self.flags_data["flags"] = kept
        self.save_flags()
        return removed


# ---- Memome Graph, Privacy Gate, Epigenetic Affinity, & Hotspot Scoring --------------------


@dataclass
class MemomeGraph:
    nodes: Dict[str, Dict[str, Any]]
    arrows: List[Dict[str, Any]]
    out_edges: Dict[str, List[Dict[str, Any]]]
    in_edges: Dict[str, List[Dict[str, Any]]]
    children: Dict[str, List[str]]
    parent_of: Dict[str, str]
    insulated_ids: Set[str]
    tag_degree: Counter
    ep_degree: Counter
    endorse_degree: Counter
    tension_degree: Counter
    engagement: Counter
    affinity_map: Dict[str, float]
    poised_ids: Set[str]
    all_flags: List[LocalFlag] = field(default_factory=list)
    built_at_ms: int = 0
    base_insulated_ids: Set[str] = field(default_factory=set)


def compute_epigenetic_affinity(
    flags: Sequence[LocalFlag],
    now: int,
    *,
    species: Optional[str] = None,
) -> Tuple[Dict[str, float], Set[str], Set[str]]:
    """
    Compute per-target binding affinity multiplier with Human Epistasis:
      - Human `inhibit >= 5.0` -> `0.0` (hard silence)
      - Human soft `inhibit` sets a ceiling that automated `promote` flags cannot exceed
      - `mark_kind == 'insulator'` marks CTCF walls
      - `mark_kind == 'poised'` marks bivalent tension hotspots
    When `species` is provided, strictly filters flags to `f.species in ("*", species)`.
    """
    grouped: Dict[str, List[LocalFlag]] = defaultdict(list)
    insulators: Set[str] = set()
    poised: Set[str] = set()
    norm_sp = species.strip().lower() if species else None

    for f in flags:
        if not f.target_id:
            continue
        if norm_sp is not None and f.species.strip().lower() not in ("*", norm_sp):
            continue
        if f.expires_at is not None and f.expires_at <= now:
            continue
        if f.mark_kind == "insulator":
            insulators.add(f.target_id)
            continue
        if f.mark_kind == "poised":
            poised.add(f.target_id)
            continue
        grouped[f.target_id].append(f)

    affinity: Dict[str, float] = {}
    for tid, tflags in grouped.items():
        if any(
            f.source == "human" and f.polarity == "inhibit" and f.strength >= HARD_INHIBIT_STRENGTH
            for f in tflags
        ):
            affinity[tid] = 0.0
            continue

        human_mult = 1.0
        auto_mult = 1.0
        human_inhibited = False
        for f in tflags:
            decay = 1.0
            if f.expires_at is not None and f.expires_at > f.updated_at:
                total = max(1, f.expires_at - f.updated_at)
                rem = max(0, f.expires_at - now)
                decay = max(0.25, min(1.0, 0.25 + 0.75 * (rem / total)))
            if f.source == "human":
                eff = f.strength * decay * 1.5
                if f.polarity == "promote":
                    human_mult *= 1.0 + eff
                else:
                    human_inhibited = True
                    human_mult /= 1.0 + eff
            else:
                auth = 1.15 if f.source == "system" else 1.0
                eff = f.strength * decay * auth
                if f.polarity == "promote":
                    auto_mult *= 1.0 + eff
                else:
                    auto_mult /= 1.0 + eff

        # Human Epistasis: automated promotes cannot lift a human-inhibited locus above human_mult
        if human_inhibited and auto_mult > 1.0:
            auto_mult = 1.0
        combined = max(0.02, min(16.0, human_mult * auto_mult))
        affinity[tid] = combined

    return affinity, insulators, poised


def build_memome_graph(
    raw_nodes: Sequence[Dict[str, Any]],
    raw_arrows: Sequence[Dict[str, Any]],
    flags: Sequence[LocalFlag],
    now: int,
    *,
    species: Optional[str] = None,
) -> MemomeGraph:
    """
    Build a strictly fail-closed readable graph from `field_state` (or subgraph snapshots).
    Mirrors Rust `node_effective_visibility` (`schema.rs`) and `buildOntologyVaultOnlySet`:
    - Propagates `vault_only` / `off_the_record` / `shredded` (checked in BOTH `meta` and
      `local_meta`) bidirectionally across ALL `causal` and `structural` arrows (regardless of
      `status` or `valid_until`) and across `parent_id`.
    - Blocks pruned nodes (`ui_state == 'pruned'`) and pruned `replies_to` tombstones.
    - Excludes secret-only `#meme` hubs (`secret_deg > 0 and visible_deg == 0`).
    """
    by_id: Dict[str, Dict[str, Any]] = {}
    confidential: Set[str] = set()
    pruned_nodes: Set[str] = set()
    parent_links: Dict[str, str] = {}

    for n in raw_nodes:
        nid = str(n.get("id", ""))
        if not nid:
            continue
        by_id[nid] = n
        pid = n.get("parent_id")
        if isinstance(pid, str) and pid:
            parent_links[nid] = pid
        meta = parse_json_obj(n.get("meta_json"))
        local_meta = parse_json_obj(n.get("local_meta_json"))
        is_conf = (
            n.get("visibility") == "vault_only"
            or bool(meta.get("off_the_record"))
            or bool(local_meta.get("off_the_record"))
            or bool(meta.get("shredded"))
            or bool(local_meta.get("shredded"))
        )
        is_pruned = meta.get("ui_state") == "pruned" or local_meta.get("ui_state") == "pruned"
        if is_conf:
            confidential.add(nid)
        if is_pruned:
            pruned_nodes.add(nid)

    # Bidirectional adjacency for `parent_id` and ALL `causal`/`structural` arrows (including
    # `contains`, `replies_to`, `forks_from`, `merges`, `span_of`, `member_of`, even if pruned)
    # so `vault_only` / `off_the_record` / `shredded` propagates fail-closed identically to Rust.
    conf_adj: Dict[str, List[str]] = defaultdict(list)
    child_adj: Dict[str, List[str]] = defaultdict(list)
    for child_id, pid in parent_links.items():
        conf_adj[pid].append(child_id)
        conf_adj[child_id].append(pid)
        child_adj[pid].append(child_id)

    for a in raw_arrows:
        src = str(a.get("source_id", ""))
        dst = str(a.get("target_id", ""))
        role = str(a.get("role", ""))
        atype = str(a.get("type", ""))
        status = str(a.get("status", ""))
        if role in ("causal", "structural") or atype in (
            "contains",
            "replies_to",
            "forks_from",
            "merges",
            "span_of",
            "member_of",
        ):
            if src and dst:
                conf_adj[src].append(dst)
                conf_adj[dst].append(src)
        if status == "pruned" and atype == "replies_to" and src:
            pruned_nodes.add(src)
        elif status != "pruned" and atype == "contains" and src and dst:
            child_adj[src].append(dst)

    # 1. Fail-closed bidirectional BFS for confidentiality (`vault_only`/`off_the_record`/`shredded`).
    q = deque(confidential)
    while q:
        cur = q.popleft()
        for nxt in conf_adj.get(cur, ()):
            if nxt not in confidential:
                confidential.add(nxt)
                q.append(nxt)

    # 2. Downward BFS for pruned nodes along structural children.
    pq = deque(pruned_nodes)
    while pq:
        cur = pq.popleft()
        for nxt in child_adj.get(cur, ()):
            if nxt not in pruned_nodes:
                pruned_nodes.add(nxt)
                pq.append(nxt)

    blocked: Set[str] = confidential | pruned_nodes

    # 3. Exclude secret-only `#meme` hubs whose only active `tagged_with` witnesses are confidential.
    meme_secret_deg: Counter = Counter()
    meme_visible_deg: Counter = Counter()
    for a in raw_arrows:
        if a.get("status") == "pruned" or a.get("valid_until") is not None:
            continue
        if a.get("role") == "associative" and a.get("type") == "tagged_with":
            src = str(a.get("source_id", ""))
            dst = str(a.get("target_id", ""))
            dst_node = by_id.get(dst)
            if not dst_node or dst_node.get("kind") != "meme":
                continue
            if src in confidential:
                meme_secret_deg[dst] += 1
            elif src in by_id and src not in blocked:
                meme_visible_deg[dst] += 1
    for mid, sdeg in meme_secret_deg.items():
        if sdeg > 0 and meme_visible_deg.get(mid, 0) == 0:
            blocked.add(mid)

    readable_nodes = {nid: n for nid, n in by_id.items() if nid not in blocked}

    active_arrows: List[Dict[str, Any]] = []
    out_edges: Dict[str, List[Dict[str, Any]]] = defaultdict(list)
    in_edges: Dict[str, List[Dict[str, Any]]] = defaultdict(list)
    children: Dict[str, List[str]] = defaultdict(list)
    parent_of: Dict[str, str] = {}

    tag_degree: Counter = Counter()
    ep_degree: Counter = Counter()
    endorse_degree: Counter = Counter()
    tension_degree: Counter = Counter()
    engagement: Counter = Counter()

    for nid, pid in parent_links.items():
        if nid in readable_nodes and pid in readable_nodes:
            parent_of[nid] = pid
            children[pid].append(nid)

    for a in raw_arrows:
        if a.get("status") == "pruned" or a.get("valid_until") is not None:
            continue
        src = str(a.get("source_id", ""))
        dst = str(a.get("target_id", ""))
        if src not in readable_nodes or dst not in readable_nodes:
            continue
        active_arrows.append(a)
        out_edges[src].append(a)
        in_edges[dst].append(a)
        atype = str(a.get("type", ""))

        if atype == "contains":
            if dst not in parent_of:
                parent_of[dst] = src
            if dst not in children[src]:
                children[src].append(dst)
        elif atype == "tagged_with":
            tag_degree[dst] += 1
            tag_degree[src] += 1
        elif atype in EPISTEMIC_ARROW_TYPES:
            ep_degree[src] += 1
            ep_degree[dst] += 1
        if atype in ENDORSE_ARROW_TYPES:
            endorse_degree[src] += 1
            endorse_degree[dst] += 1
        if atype in TENSION_ARROW_TYPES:
            tension_degree[src] += 1
            tension_degree[dst] += 1

        eng = int(a.get("canon_hits") or 0) + int(a.get("ghost_hits") or 0) + abs(int(a.get("votes") or 0))
        if eng > 0:
            engagement[src] += eng
            engagement[dst] += eng

    affinity_map, explicit_insulators, poised_ids = compute_epigenetic_affinity(
        flags, now, species=species
    )

    # Identify CTCF-style insulated hubs (filename/stopword memes, crawler genes, + unbacked super-hubs)
    base_insulated_ids: Set[str] = set()
    for nid, n in readable_nodes.items():
        meta = parse_json_obj(n.get("meta_json"))
        if meta.get("stet_role") == "crawler_gene":
            base_insulated_ids.add(nid)
            continue
        if n.get("kind") == "meme":
            lbl = str(n.get("content", ""))
            if is_noise_meme_label(lbl) or (tag_degree[nid] >= 75 and ep_degree[nid] == 0):
                base_insulated_ids.add(nid)
    insulated_ids: Set[str] = base_insulated_ids | explicit_insulators

    return MemomeGraph(
        nodes=readable_nodes,
        arrows=active_arrows,
        out_edges=out_edges,
        in_edges=in_edges,
        children=children,
        parent_of=parent_of,
        insulated_ids=insulated_ids,
        tag_degree=tag_degree,
        ep_degree=ep_degree,
        endorse_degree=endorse_degree,
        tension_degree=tension_degree,
        engagement=engagement,
        affinity_map=affinity_map,
        poised_ids=poised_ids,
        all_flags=list(flags),
        built_at_ms=now,
        base_insulated_ids=base_insulated_ids,
    )


def graph_for_species(
    graph: MemomeGraph,
    species: str,
    *,
    extra_flags: Sequence[LocalFlag] = (),
    now: Optional[int] = None,
) -> MemomeGraph:
    """Return a view of `graph` whose epigenetic affinity/insulators/poised sets are strictly filtered to `species` or `*`."""
    ts = now if now is not None else (graph.built_at_ms or now_ms())
    combined_flags = list(graph.all_flags) + list(extra_flags)
    aff, explicit_ins, poised = compute_epigenetic_affinity(combined_flags, ts, species=species)
    return MemomeGraph(
        nodes=graph.nodes,
        arrows=graph.arrows,
        out_edges=graph.out_edges,
        in_edges=graph.in_edges,
        children=graph.children,
        parent_of=graph.parent_of,
        insulated_ids=(graph.base_insulated_ids or graph.insulated_ids) | explicit_ins,
        tag_degree=graph.tag_degree,
        ep_degree=graph.ep_degree,
        endorse_degree=graph.endorse_degree,
        tension_degree=graph.tension_degree,
        engagement=graph.engagement,
        affinity_map=aff,
        poised_ids=poised,
        all_flags=combined_flags,
        built_at_ms=ts,
        base_insulated_ids=graph.base_insulated_ids,
    )


def effective_affinity(graph: MemomeGraph, node_id: str) -> float:
    own = graph.affinity_map.get(node_id)
    if own == 0.0:
        return 0.0
    pid = graph.parent_of.get(node_id)
    if pid and graph.affinity_map.get(pid) == 0.0 and (own is None or own <= 1.0):
        return 0.0
    return own if own is not None else 1.0


@dataclass
class HotspotCandidate:
    node_id: str
    kind: str
    stratum: str  # "meme" | "essay" | "prompt"
    title: str
    score: float
    struct_score: float
    recency_score: float
    tension_score: float
    epigenetic_mult: float
    refractory_mult: float
    ep_deg: int
    tag_deg: int


def score_hotspots(
    graph: MemomeGraph,
    state: WenStateStore,
    now: int,
    focus: str = "all",
    essay_dampening: Optional[Dict[str, float]] = None,
    topic_seed_set: Optional[Set[str]] = None,
) -> List[HotspotCandidate]:
    """
    Score all eligible human memome loci into a ranked hotspot field.
    Balances structural importance, recency, epistemic tension, epigenetic flags,
    and exponential refractory cooldowns.
    """
    essay_dampening = essay_dampening or {}
    topic_seed_set = topic_seed_set or set()
    candidates: List[HotspotCandidate] = []
    seen_title_norm: Set[str] = set()

    # Pre-sort by created_at DESC so deduplicating exact duplicate essay imports keeps newest
    ordered_nodes = sorted(
        graph.nodes.values(),
        key=lambda n: (int(n.get("created_at") or 0), str(n.get("id", ""))),
        reverse=True,
    )

    for n in ordered_nodes:
        nid = str(n.get("id", ""))
        kind = str(n.get("kind", ""))
        author_role = str(n.get("author_role", "human"))
        if author_role == "bot" or kind not in ("meme", "motif", "block", "turn_user"):
            continue
        if nid in graph.insulated_ids:
            continue

        epi_mult = effective_affinity(graph, nid)
        if epi_mult <= 0.0:
            continue

        content = str(n.get("content", "")).strip()
        if not content:
            continue

        created_at = int(n.get("created_at") or 0)
        age_ms = max(0, now - created_at)
        recency = 2.0 * (2.0 ** (-(age_ms / RECENCY_FAST_HALF_LIFE_MS))) + 0.8 * (
            2.0 ** (-(age_ms / RECENCY_SLOW_HALF_LIFE_MS))
        )

        ep_d = graph.ep_degree[nid]
        tag_d = graph.tag_degree[nid]
        eng = graph.engagement[nid]

        # Tension / bivalent poisedness bonus
        tension = 0.0
        if nid in graph.poised_ids:
            tension += 2.0
        if graph.endorse_degree[nid] > 0 and graph.tension_degree[nid] > 0:
            tension += 1.6
        elif graph.tension_degree[nid] > 0:
            tension += 0.8

        stratum = ""
        struct = 0.0
        label = ""

        if kind in ("meme", "motif"):
            if focus not in ("all", "memes"):
                continue
            if kind == "meme" and is_noise_meme_label(content):
                continue
            # Exclude memes that have zero connections at all (unless explicitly matched by --topic)
            if kind == "meme" and ep_d == 0 and tag_d == 0 and epi_mult <= 1.0 and nid not in topic_seed_set:
                continue
            stratum = "meme"
            idf_tag = min(tag_d, 40) / math.log(math.e + tag_d)
            struct = (
                3.6 * math.log1p(ep_d)
                + 1.15 * idf_tag
                + 0.85 * math.log1p(eng)
                + (2.2 if kind == "motif" else 0.0)
            )
            label = excerpt(content, 100)
            # Deduplicate identical normalized meme labels
            norm_lbl = collapse_ws(content).lower()
            if norm_lbl in seen_title_norm:
                continue
            seen_title_norm.add(norm_lbl)

        elif kind == "block":
            if focus not in ("all", "essays"):
                continue
            kids = graph.children.get(nid, [])
            is_doc_root = len(kids) >= 3 and (nid not in graph.parent_of)
            if is_doc_root:
                title, body = extract_title_and_body(content)
                # Skip raw quotation archives / index / excerpt meta-files
                low_t = (title or content[:80]).lower()
                if any(
                    k in low_t
                    for k in (
                        "quote list",
                        "quotation archive",
                        "source-list",
                        "key excerpts",
                        "essays — index",
                        "— index",
                        "changelog",
                    )
                ):
                    continue
                if title:
                    norm_t = collapse_ws(title).lower()
                    if norm_t in seen_title_norm:
                        continue
                    seen_title_norm.add(norm_t)
                # Count non-insulated meme connections across root + children
                child_meme_links = 0
                for cid in kids[:60]:
                    for a in graph.out_edges.get(cid, ()):
                        if a.get("type") == "tagged_with" and a.get("target_id") not in graph.insulated_ids:
                            child_meme_links += 1
                struct = (
                    1.65 * math.log1p(min(len(kids), 120))
                    + 1.3 * math.log1p(child_meme_links)
                    + 2.4 * math.log1p(ep_d)
                    + 0.6 * math.log1p(eng)
                )
                label = excerpt(title or body, 100)
                stratum = "essay"
            else:
                # Cheap connection check BEFORE regex prose/code analysis (huge speedup on 10k blocks)
                if len(content) < 120:
                    continue
                linked_clean_memes = sum(
                    1
                    for a in graph.out_edges.get(nid, ())
                    if a.get("type") == "tagged_with" and a.get("target_id") not in graph.insulated_ids
                )
                if linked_clean_memes == 0 and ep_d == 0 and epi_mult <= 1.0 and nid not in topic_seed_set:
                    continue
                title, body = extract_title_and_body(content)
                if len(body) < 110 or not is_substantive_prose(content, min_words=18):
                    continue
                struct = (
                    2.6 * math.log1p(ep_d)
                    + 1.4 * math.log1p(linked_clean_memes)
                    + 0.7 * math.log1p(eng)
                    + min(1.0, len(body) / 600.0)
                    + (1.5 if nid in topic_seed_set else 0.0)
                )
                parent_title = None
                pid = graph.parent_of.get(nid)
                if pid and pid in graph.nodes:
                    parent_title, _ = extract_title_and_body(str(graph.nodes[pid].get("content", "")))
                label = f"{excerpt(parent_title, 40)} :: {excerpt(body, 60)}" if parent_title else excerpt(body, 100)
                stratum = "essay"

        elif kind == "turn_user":
            if focus not in ("all", "prompts"):
                continue
            # Recent substantive prompts (within 45 days or human-promoted)
            if age_ms > 45 * 24 * 3600 * 1000 and epi_mult <= 1.0:
                continue
            if not is_substantive_prompt(content):
                continue
            words = WORD_RE.findall(content)
            lex_rich = len({w.lower() for w in words}) / max(len(words), 1)
            struct = (
                1.4 * math.log1p(min(len(words), 180) / 15.0)
                + 1.5 * lex_rich
                + 2.2 * math.log1p(ep_d)
                + 0.8 * math.log1p(tag_d)
            )
            label = excerpt(content, 100)
            stratum = "prompt"

        if struct <= 0.1:
            continue

        refrac = state.refractory_factor(nid, now)
        root_id = graph.parent_of.get(nid, nid)
        root_damp = essay_dampening.get(root_id, 1.0)
        total = (struct + recency + tension) * epi_mult * refrac * root_damp

        candidates.append(
            HotspotCandidate(
                node_id=nid,
                kind=kind,
                stratum=stratum,
                title=label,
                score=round(total, 4),
                struct_score=round(struct, 3),
                recency_score=round(recency, 3),
                tension_score=round(tension, 3),
                epigenetic_mult=round(epi_mult, 3),
                refractory_mult=round(refrac, 3),
                ep_deg=ep_d,
                tag_deg=tag_d,
            )
        )

    candidates.sort(key=lambda c: (c.score, c.node_id), reverse=True)
    return candidates


# ---- Markov Walk & Receptive-Field Patch Dilation ------------------------------------------


def sample_weighted(items: Sequence[Any], weights: Sequence[float], rng: random.Random) -> Any:
    total = sum(max(0.0, w) for w in weights)
    if total <= 0.0:
        return rng.choice(items)
    r = rng.random() * total
    acc = 0.0
    for item, w in zip(items, weights):
        acc += max(0.0, w)
        if r <= acc:
            return item
    return items[-1]


def markov_walk_from_seed(
    graph: MemomeGraph,
    seed_id: str,
    state: WenStateStore,
    now: int,
    hops: int,
    rng: random.Random,
    visited_this_run: Set[str],
) -> Tuple[str, List[str]]:
    """
    Execute a short self-avoiding Markov walk from `seed_id` over readable non-insulated edges.
    Returns `(landing_node_id, walk_path)`.
    """
    cur = seed_id
    path = [cur]
    seen_local = {cur}

    for _ in range(max(0, hops)):
        neighbors: List[Tuple[str, float]] = []
        for a in list(graph.out_edges.get(cur, ())) + list(graph.in_edges.get(cur, ())):
            src = str(a.get("source_id", ""))
            dst = str(a.get("target_id", ""))
            nxt = dst if src == cur else src
            if nxt in seen_local or nxt in graph.insulated_ids or nxt not in graph.nodes:
                continue
            node = graph.nodes[nxt]
            if node.get("author_role") == "bot" or node.get("kind") not in ("meme", "motif", "block", "turn_user"):
                continue
            aff = effective_affinity(graph, nxt)
            if aff <= 0.0:
                continue
            atype = str(a.get("type", ""))
            base_w = WALK_EDGE_WEIGHTS.get(atype, 0.8)
            if atype == "tagged_with":
                # IDF dampen transitions through broad memes
                base_w /= math.log(math.e + graph.tag_degree[nxt])
            refrac = state.refractory_factor(nxt, now)
            run_pen = 0.25 if nxt in visited_this_run else 1.0
            w = base_w * float(a.get("weight") or 1.0) * aff * refrac * run_pen
            if w > 0.01:
                neighbors.append((nxt, w))

        if not neighbors:
            break
        # 30% chance to stay on a strong hotspot rather than drifting off into a peripheral child
        if len(path) == 1 and rng.random() < 0.30:
            break
        nxt = sample_weighted([n for n, _ in neighbors], [w for _, w in neighbors], rng)
        path.append(nxt)
        seen_local.add(nxt)
        cur = nxt

    return cur, path


@dataclass
class ReceptivePatch:
    anchor_id: str
    anchor_kind: str
    anchor_title: str
    anchor_text: str
    walk_path: List[str]
    essay_context: Optional[str]
    linked_memes: List[str]
    typed_relations: List[str]
    neighbor_excerpts: List[str]
    boundary_insulators: List[str]
    total_chars: int
    evidence_hash: str


def dilate_receptive_patch(
    graph: MemomeGraph,
    anchor_id: str,
    walk_path: List[str],
    max_nodes: int = DEFAULT_PATCH_MAX_NODES,
    max_chars: int = DEFAULT_PATCH_MAX_CHARS,
) -> ReceptivePatch:
    """
    TAD-bounded receptive-field patch dilation around `anchor_id`:
      1. Core anchor + parent essay title (if block)
      2. Direct non-insulated #memes & typed epistemic relations (entails/supports/contradicts/etc.)
      3. Representative children (if essay root) or sibling/linked prose neighbors
      4. Stops at CTCF insulated hubs & deduplicates near-identical blocks (Jaccard >= 0.72)
    """
    anchor = graph.nodes[anchor_id]
    anchor_kind = str(anchor.get("kind", ""))
    raw_content = str(anchor.get("content", "")).strip()
    title, body = extract_title_and_body(raw_content)
    anchor_title = excerpt(title or body or raw_content, 120)
    anchor_text = (body or raw_content)[:1800]

    essay_context: Optional[str] = None
    pid = graph.parent_of.get(anchor_id)
    if pid and pid in graph.nodes:
        pt, pb = extract_title_and_body(str(graph.nodes[pid].get("content", "")))
        essay_context = excerpt(pt or pb, 160)

    linked_memes: List[str] = []
    seen_memes: Set[str] = set()
    typed_relations: List[str] = []
    neighbor_excerpts: List[str] = []
    boundary_insulators: List[str] = []
    incident_arrow_ids: List[str] = []
    seen_token_sets: List[Set[str]] = [token_set(anchor_text)]

    chars_used = len(anchor_text) + len(essay_context or "")
    nodes_used = 1

    def add_neighbor_text(label: str, text: str) -> bool:
        nonlocal chars_used, nodes_used
        if nodes_used >= max_nodes or chars_used >= max_chars:
            return False
        ts = token_set(text)
        if ts and any(jaccard(ts, prev) >= 0.72 for prev in seen_token_sets):
            return False
        remaining = max_chars - chars_used
        if remaining < 120:
            return False
        piece = excerpt(text, min(680, remaining))
        neighbor_excerpts.append(f"[{label}] {piece}")
        seen_token_sets.append(ts)
        chars_used += len(piece) + len(label) + 4
        nodes_used += 1
        return True

    # Inspect direct edges around anchor
    all_incident = list(graph.out_edges.get(anchor_id, ())) + list(graph.in_edges.get(anchor_id, ()))
    # Prioritize epistemic arrows first, then tagged_with, then contains
    def edge_priority(a: Dict[str, Any]) -> Tuple[int, float]:
        t = str(a.get("type", ""))
        if t in EPISTEMIC_ARROW_TYPES:
            return (0, -float(a.get("weight") or 1.0))
        if t == "tagged_with":
            return (1, -float(a.get("weight") or 1.0))
        return (2, -float(a.get("weight") or 1.0))

    for a in sorted(all_incident, key=edge_priority):
        aid = str(a.get("id", ""))
        src = str(a.get("source_id", ""))
        dst = str(a.get("target_id", ""))
        other_id = dst if src == anchor_id else src
        atype = str(a.get("type", ""))

        if other_id in graph.insulated_ids:
            other_lbl = excerpt(str(graph.nodes[other_id].get("content", "")), 40)
            if other_lbl not in boundary_insulators:
                boundary_insulators.append(other_lbl)
            continue
        if other_id not in graph.nodes:
            continue
        other = graph.nodes[other_id]
        if other.get("author_role") == "bot":
            continue
        if effective_affinity(graph, other_id) <= 0.0:
            continue

        incident_arrow_ids.append(aid)
        other_kind = str(other.get("kind", ""))
        other_content = str(other.get("content", "")).strip()

        if atype == "tagged_with" and other_kind in ("meme", "motif"):
            lbl = excerpt(other_content, 100)
            if lbl.lower() not in seen_memes and not is_noise_meme_label(lbl):
                seen_memes.add(lbl.lower())
                linked_memes.append(lbl)
        elif atype in EPISTEMIC_ARROW_TYPES and len(typed_relations) < 10:
            direction = "-->" if src == anchor_id else "<--"
            other_short = excerpt(other_content, 120)
            typed_relations.append(f"{direction} [{atype}] {other_short}")
        elif other_kind in ("block", "turn_user") and is_substantive_prose(other_content, min_words=10):
            _, obody = extract_title_and_body(other_content)
            add_neighbor_text(f"{other_kind}/{atype}", obody)

    # If anchor is an essay root block with children, pull representative substantive paragraphs
    if anchor_kind == "block" and graph.children.get(anchor_id):
        kids = graph.children[anchor_id]
        # Prefer children that have non-insulated meme tags or substantive length
        scored_kids: List[Tuple[int, str]] = []
        for cid in kids:
            if cid not in graph.nodes:
                continue
            cn = graph.nodes[cid]
            cc = str(cn.get("content", "")).strip()
            if not is_substantive_prose(cc, min_words=14):
                continue
            m_cnt = 0
            for a in graph.out_edges.get(cid, ()):
                if a.get("type") == "tagged_with":
                    tid = str(a.get("target_id", ""))
                    if tid not in graph.insulated_ids and tid in graph.nodes:
                        m_cnt += 1
                        mlbl = excerpt(str(graph.nodes[tid].get("content", "")), 90)
                        if mlbl.lower() not in seen_memes and len(linked_memes) < 10:
                            seen_memes.add(mlbl.lower())
                            linked_memes.append(mlbl)
            scored_kids.append((m_cnt * 100 + min(len(cc), 600), cid))
        scored_kids.sort(reverse=True)
        for _, cid in scored_kids:
            _, cbody = extract_title_and_body(str(graph.nodes[cid].get("content", "")))
            if not add_neighbor_text("essay_block", cbody):
                break

    # If anchor is a #meme, pull a few prose blocks tagged with it so the LLM sees Peter's real usage
    if anchor_kind in ("meme", "motif"):
        for a in graph.in_edges.get(anchor_id, ()):
            if a.get("type") != "tagged_with":
                continue
            src_id = str(a.get("source_id", ""))
            if src_id not in graph.nodes:
                continue
            sn = graph.nodes[src_id]
            if sn.get("author_role") == "bot":
                continue
            sc = str(sn.get("content", "")).strip()
            if is_substantive_prose(sc, min_words=10):
                _, sbody = extract_title_and_body(sc)
                if not add_neighbor_text("tagged_passage", sbody):
                    break

    incident_arrow_ids.sort()
    ev_hash = hashlib.sha256(
        f"wen.patch.v1\0{anchor_id}\0{'|'.join(incident_arrow_ids)}".encode("utf-8")
    ).hexdigest()[:24]

    return ReceptivePatch(
        anchor_id=anchor_id,
        anchor_kind=anchor_kind,
        anchor_title=anchor_title,
        anchor_text=anchor_text,
        walk_path=walk_path,
        essay_context=essay_context,
        linked_memes=linked_memes[:10],
        typed_relations=typed_relations[:10],
        neighbor_excerpts=neighbor_excerpts,
        boundary_insulators=boundary_insulators[:8],
        total_chars=chars_used,
        evidence_hash=ev_hash,
    )


def passes_pause_release_gate(patch: ReceptivePatch) -> Tuple[bool, str]:
    """Deterministic pre-LLM gate: skip code chatter, empty stubs, or non-conceptual regions."""
    combined = "\n".join(
        [patch.anchor_text]
        + patch.linked_memes
        + patch.typed_relations
        + patch.neighbor_excerpts
    )
    if code_ratio(combined) > 0.40:
        return False, "patch is predominantly code or shell output"
    words = WORD_RE.findall(combined)
    if patch.anchor_kind in ("meme", "motif"):
        if len(words) < 3:
            return False, "meme patch lacks sufficient conceptual context"
    else:
        if len(words) < 12:
            return False, "patch has too little substantive prose"
    return True, "ok"


# ---- LLM Synthesis & Strict Output Validation ----------------------------------------------

WEN_SYSTEM_PROMPT_BASE = """You are Wén (文), a subconscious memome crawler specializing in classical Chinese philology, character paleography/structure (字解), and the full breadth of Chinese philosophy and craft (典引).

You are given a dilated receptive-field patch from the user's personal philosophical/technical memome (essays, Credo claims, #memes, and active prompts). Your job is to decide whether a single *small, luminous, structurally sharp* snippet of Chinese thought and/or Chinese characters genuinely illuminates THIS exact topic — or to return NO_OP.

HARD RULES (VIOLATIONS ARE REJECTED):
1. BITE-SIZED MARGINALIA ONLY: `snippet` must be 2–3 crisp sentences (<= 380 chars) and `divergence_or_edge` <= 180 chars. Never write a mini-essay.
2. LANGUAGE: {lang_rule}
3. PICK THE SHARPEST LENS AND VARY TRADITIONS:
   - `"character"` (字解): Unpack 1–2 characters (use traditional form when paleography/components depend on it, e.g. 聽, 誠, 幾, 勢, 覺, 慎, 默, 恕, 文, 理, 度, 微, 化, 反, 味, 脈, 機, 契, 格). Give accurate pinyin with tone marks and ONLY verified paleographic / Shuowen (说文解字) / oracle-bone / bronze-script component structure. NEVER invent folk etymologies!
   - `"thought"` (典引): Cite ONE brief verbatim classical Chinese line/concept with pinyin and exact source across the FULL breadth of Chinese thought — Zhuangzi 《庄子》, Laozi 《道德经》, Mencius 《孟子》, Xunzi 《荀子》, Yijing 《易经·系辞》, Wang Yangming 《传习录》, Analects 《论语》, Liji 《礼记》, Liu Xie 《文心雕龙》, Huainanzi 《淮南子》, Mozi 《墨子》, Han Feizi 《韩非子》, Guanzi 《管子》, Chan/Huayan (《六祖坛经》, 《华严》), or classical weiqi 《棋经十三篇》. Do NOT default to 《说文解字》 every time; vary widely!
   - `"both"` (字与典): Combine 1 character structural cut + 1 brief classical line when they interlock tightly.
4. PRODUCTIVE WISDOM BOUNDARIES (ANTI-PERENNIALISM): Never flatten traditions into "this says the exact same thing!" Name the exact structural resonance AND — whenever real — one razor-sharp sentence (`divergence_or_edge`) naming where the Chinese concept diverges from, tests, or complicates the user's framing.
5. ZERO CLICHÉS / ZERO FORTUNE COOKIES: Never use hackneyed aphorisms ("journey of a thousand miles", "crisis = danger + opportunity", generic "balance of yin and yang"). NEVER repeat characters in `avoid_characters` or overuse sources in `avoid_sources`.
6. DEFAULT TO NO_OP: If the patch is mostly software logistics, debugging, or only admits a forced surface pun, return NO_OP.

OUTPUT STRICT JSON ONLY (one JSON object, no markdown fences, no commentary outside JSON):

For NO_OP:
{"action": "NO_OP", "reason": "<one sentence>"}

For GLOSS:
{
  "action": "GLOSS",
  "mode": "character" | "thought" | "both",
  "characters": "<1-4 hanzi focal term/character(s), e.g. 聽 or 幾微 or 勢>",
  "pinyin": "<pinyin with tone marks, e.g. tīng or jī wēi or shì>",
  "source": "<exact classical book + chapter, e.g. 《庄子·人间世》 or 《荀子·正名》 or 《说文解字》>",
  "original_quote": "<short verbatim classical Chinese phrase if mode is thought/both, else empty string>",
  "snippet": "<2-3 tight sentences tied directly to THIS hotspot's exact idea>",
  "divergence_or_edge": "<one concise sentence or empty string: where the Chinese frame pushes back or diverges from the user's framing>",
  "salience": 0.0-1.0,
  "rationale": "<one short line explaining why this anchor earns this gloss>"
}"""


def build_system_prompt(lang: str = "en") -> str:
    if lang == "zh":
        rule = "Write `snippet`, `divergence_or_edge`, and `rationale` in crisp, classical-literate Chinese (简洁现代汉语，夹注关键古文与拼音)."
    else:
        rule = (
            "Write `snippet`, `divergence_or_edge`, and `rationale` in crisp English, embedding exact "
            "Chinese characters, pinyin, and short classical Chinese phrases inline. Never switch the prose commentary into Chinese."
        )
    return WEN_SYSTEM_PROMPT_BASE.replace("{lang_rule}", rule)


WEN_SYSTEM_PROMPT = build_system_prompt("en")


def build_user_prompt(
    patch: ReceptivePatch,
    avoid_characters: Sequence[str],
    avoid_sources: Sequence[str],
) -> str:
    parts = [
        f"ANCHOR ({patch.anchor_kind}): {patch.anchor_title}",
        f"ANCHOR TEXT:\n{patch.anchor_text}",
    ]
    if patch.essay_context:
        parts.append(f"PARENT ESSAY CONTEXT: {patch.essay_context}")
    if patch.linked_memes:
        parts.append("LINKED #MEMES:\n- " + "\n- ".join(patch.linked_memes))
    if patch.typed_relations:
        parts.append("TYPED ARGUMENT RELATIONS:\n- " + "\n- ".join(patch.typed_relations))
    if patch.neighbor_excerpts:
        parts.append("NEIGHBORING MEMOME PASSAGES:\n" + "\n".join(patch.neighbor_excerpts))
    if avoid_characters:
        parts.append("RECENTLY RAISED CHARACTERS (DO NOT REPEAT): " + ", ".join(avoid_characters[-25:]))
    if avoid_sources:
        parts.append(
            "RECENTLY CITED SOURCES (DO NOT REUSE THE SAME SOURCE BACK-TO-BACK; PICK A DIFFERENT CLASSICAL TEXT OR TRADITION): "
            + ", ".join(avoid_sources[-15:])
        )
    parts.append("Respond with ONE strict JSON object (`NO_OP` or `GLOSS`).")
    return "\n\n".join(parts)


@dataclass
class ValidatedGloss:
    mode: str
    characters: str
    pinyin: str
    source: str
    original_quote: str
    snippet: str
    divergence_or_edge: str
    salience: float
    rationale: str
    formatted_card: str


def strip_json_fences(raw: str) -> str:
    s = raw.strip()
    if s.startswith("```"):
        s = re.sub(r"^```(?:json)?\s*", "", s)
        s = re.sub(r"\s*```$", "", s)
    # Extract outermost JSON object if wrapped by stray text
    first = s.find("{")
    last = s.rfind("}")
    if first != -1 and last != -1 and last > first:
        return s[first : last + 1]
    return s


def format_gloss_card(
    mode: str,
    characters: str,
    pinyin: str,
    source: str,
    original_quote: str,
    snippet: str,
    divergence_or_edge: str,
) -> str:
    mode_zh = {"character": "字解", "thought": "典引", "both": "字与典"}.get(mode, "文")
    header = f"【文 · {mode_zh}】{characters} ({pinyin})"
    if source:
        header += f" — {source}"
    lines = [header]
    if original_quote:
        q = original_quote.strip().strip("「」\"'")
        lines.append(f"「{q}」")
    lines.append(snippet.strip())
    if divergence_or_edge:
        lines.append(f"Edge: {divergence_or_edge.strip()}")
    return "\n".join(lines)


def validate_wen_reply(
    raw_reply: str,
    avoid_characters: Sequence[str] = (),
    *,
    require_cjk: bool = True,
    min_salience: float = MIN_GLOSS_SALIENCE,
    max_card_chars: int = MAX_CARD_CHARS,
    banned_cliches: Sequence[str] = BANNED_CLICHES,
) -> Tuple[Optional[ValidatedGloss], Optional[str]]:
    """
    Validate raw model output against the strict `wen` / declarative gene contract.
    Returns `(ValidatedGloss, None)` on accepted GLOSS, or `(None, reason)` on NO_OP / rejection.
    """
    cleaned = strip_json_fences(raw_reply)
    try:
        obj = json.loads(cleaned)
    except json.JSONDecodeError as e:
        return None, f"malformed JSON: {e}"
    if not isinstance(obj, dict):
        return None, "reply must be a JSON object"

    action = str(obj.get("action", "")).strip().upper()
    if action == "NO_OP":
        reason = str(obj.get("reason", "")).strip() or "model returned NO_OP"
        return None, f"NO_OP: {reason}"
    if action != "GLOSS":
        return None, f"unknown action `{action}`"

    mode = str(obj.get("mode", "")).strip().lower()
    if mode not in ("character", "thought", "both"):
        return None, f"invalid mode `{mode}`"

    characters = collapse_ws(str(obj.get("characters", "")))
    pinyin = collapse_ws(str(obj.get("pinyin", "")))
    source = collapse_ws(str(obj.get("source", "")))
    original_quote = collapse_ws(str(obj.get("original_quote", "")))
    snippet = collapse_ws(str(obj.get("snippet", "")))
    divergence = collapse_ws(str(obj.get("divergence_or_edge", "")))
    rationale = collapse_ws(str(obj.get("rationale", "")))

    if not characters:
        return None, "missing `characters`"
    if require_cjk and not CJK_RE.search(characters):
        return None, "missing CJK hanzi in `characters`"
    if len(characters) > 24:
        return None, "`characters` too long (must be a focal character or short term)"
    if require_cjk and not pinyin:
        return None, "missing `pinyin`"
    if not snippet or len(snippet) < 25:
        return None, "`snippet` is empty or too short"
    if not rationale:
        return None, "missing `rationale`"
    if mode in ("thought", "both") and not source:
        return None, f"mode `{mode}` requires a classical `source`"
    if require_cjk and mode in ("thought", "both") and original_quote and not CJK_RE.search(original_quote):
        return None, "`original_quote` must contain Chinese text"

    try:
        salience = float(obj.get("salience", 0.0))
    except (TypeError, ValueError):
        return None, "non-numeric `salience`"
    if not math.isfinite(salience) or salience < 0.0 or salience > 1.0:
        return None, "salience out of [0.0, 1.0]"
    if salience < min_salience:
        return None, f"salience {salience:.2f} below admission floor {min_salience:.2f}"

    low_all = f"{snippet} {divergence} {rationale}".lower()
    for banned in banned_cliches:
        if banned and banned.lower() in low_all:
            return None, f"rejected cliché `{banned}`"

    # Reject exact repeat of recently raised focal characters
    recent_set = {collapse_ws(c) for c in avoid_characters[-25:] if c}
    if characters in recent_set:
        return None, f"repeated recently raised characters `{characters}`"

    card = format_gloss_card(mode, characters, pinyin, source, original_quote, snippet, divergence)
    if len(card) > max_card_chars:
        return None, f"formatted card exceeds {max_card_chars} chars ({len(card)})"

    return (
        ValidatedGloss(
            mode=mode,
            characters=characters,
            pinyin=pinyin,
            source=source,
            original_quote=original_quote,
            snippet=snippet,
            divergence_or_edge=divergence,
            salience=round(salience, 4),
            rationale=rationale[:240],
            formatted_card=card,
        ),
        None,
    )


# ---- HTTP Chat Client (Aligned with stet-vault/src/v8/routing.rs) --------------------------


_SAFE_ENV_VAR_RE = re.compile(r"^[A-Z_][A-Z0-9_]*$")
_BLOCKED_ENV_VARS = frozenset({"STET_VAULT_DB", "STET_IPC_SOCKET", "STET_VAULT_KEY_HEX", "STET_VAULT_KEY_FILE"})


def is_safe_api_key_env_name(name: Optional[str]) -> bool:
    if not name or not isinstance(name, str):
        return False
    clean = name.strip()
    if not _SAFE_ENV_VAR_RE.match(clean):
        return False
    if clean in _BLOCKED_ENV_VARS or clean.startswith("STET_VAULT_KEY"):
        return False
    return True


def is_verified_loopback_http(endpoint: str) -> bool:
    try:
        parsed = urllib.parse.urlparse(endpoint.strip())
    except ValueError:
        return False
    if parsed.scheme.lower() != "http":
        return False
    host = (parsed.hostname or "").strip().lower()
    if not host:
        return False
    if host in ("localhost", "::1"):
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def validate_llm_endpoint_url(endpoint: str) -> str:
    """Allow ONLY `https://` or verified loopback `http://` endpoints; reject `file://` & cleartext remote hosts."""
    clean = endpoint.strip()
    parsed = urllib.parse.urlparse(clean)
    scheme = parsed.scheme.lower()
    host = (parsed.hostname or "").strip().lower()
    if not host:
        raise ValueError("LLM endpoint URL must specify a hostname")
    if scheme == "https":
        return clean
    if scheme == "http" and is_verified_loopback_http(clean):
        return clean
    raise ValueError(
        f"refusing unsafe LLM endpoint scheme/host (expected https:// or loopback http://, got scheme `{scheme}`)"
    )


def _is_deepseek_endpoint(endpoint: str) -> bool:
    try:
        host = (urllib.parse.urlparse(endpoint.strip()).hostname or "").strip().lower()
    except ValueError:
        return False
    return host == "api.deepseek.com" or host.endswith(".deepseek.com")


def load_api_key(env_var: Optional[str], *, allow_deepseek_fallback: bool = False) -> Optional[str]:
    """Read API key from process env (falling back to ~/.hermes/.env) with strict env-name & vault-secret guard."""
    names: List[str] = []
    if env_var:
        if not is_safe_api_key_env_name(env_var):
            raise ValueError("rejected unsafe or forbidden api_key_env variable name")
        names.append(env_var.strip())
    elif allow_deepseek_fallback:
        names.extend(["DEEPSEEK_API_KEY", "STET_COMPILE_API_KEY"])

    if not names:
        return None
    for name in names:
        val = os.environ.get(name, "").strip()
        if val:
            return val
    # Fallback: read from ~/.env if present (owner-readable)
    for env_file in (Path("~/.env").expanduser(),):
        if env_file.exists():
            try:
                for line in env_file.read_text(encoding="utf-8", errors="ignore").splitlines():
                    s = line.strip()
                    if not s or s.startswith("#") or "=" not in s:
                        continue
                    k, v = s.split("=", 1)
                    k = k.strip().removeprefix("export ").strip()
                    if k in names:
                        v = v.strip().strip('"').strip("'")
                        if v:
                            return v
            except OSError:
                pass
    return None


class _NoRedirectHandler(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        raise urllib.error.HTTPError(
            req.full_url,
            code,
            f"HTTP redirect ({code}) blocked by Stet crawler security policy",
            headers,
            fp,
        )


_NO_REDIRECT_OPENER = urllib.request.build_opener(_NoRedirectHandler())


def normalize_model_name(endpoint: str, route: str) -> str:
    low_ep = endpoint.lower()
    r = route.strip()
    if any(h in low_ep for h in ("openrouter.ai", "together.xyz", "fireworks.ai")):
        return r
    if "/" in r:
        prov, rest = r.split("/", 1)
        p = prov.strip().lower()
        if (
            (p == "deepseek" and "deepseek.com" in low_ep)
            or (p == "openai" and "openai.com" in low_ep)
            or (p == "anthropic" and "anthropic.com" in low_ep)
            or (p == "google" and "googleapis.com" in low_ep)
            or p in ("ollama", "local")
        ):
            return rest.strip()
    return r


@dataclass
class LlmEndpoint:
    endpoint: str
    model: str
    api_key: Optional[str]
    timeout_sec: float = 45.0


def resolve_llm_endpoint(
    client: Optional[StetSocketClient],
    endpoint_override: Optional[str] = None,
    model_override: Optional[str] = None,
    api_key_env_override: Optional[str] = None,
) -> LlmEndpoint:
    endpoint = (endpoint_override or "").strip()
    route = (model_override or "").strip()
    api_key_env = (api_key_env_override or "").strip() or None

    if client is not None and (not endpoint or not route):
        routing = client.try_call("get_model_routing")
        if isinstance(routing, dict):
            eff = routing.get("effective", {}).get("compile", {})
            if isinstance(eff, dict):
                if eff.get("enabled") is False and not endpoint_override:
                    raise RuntimeError(
                        "compile model slot is disabled in Stet model routing (enable it or pass --endpoint)"
                    )
                if eff.get("enabled"):
                    if not endpoint and eff.get("endpoint"):
                        endpoint = str(eff["endpoint"]).strip()
                    if not route and eff.get("route"):
                        route = str(eff["route"]).strip()
                    if not api_key_env and eff.get("api_key_env"):
                        api_key_env = str(eff["api_key_env"]).strip()

    if not endpoint:
        endpoint = "https://api.deepseek.com/v1/chat/completions"
    endpoint = validate_llm_endpoint_url(endpoint)
    if not route:
        route = "deepseek/deepseek-chat"
    model = normalize_model_name(endpoint, route)
    api_key = load_api_key(
        api_key_env,
        allow_deepseek_fallback=_is_deepseek_endpoint(endpoint) and not is_verified_loopback_http(endpoint),
    )
    return LlmEndpoint(endpoint=endpoint, model=model, api_key=api_key)


def call_chat_completion(
    ep: LlmEndpoint,
    system_prompt: str,
    user_prompt: str,
    max_tokens: int = 420,
) -> str:
    endpoint = validate_llm_endpoint_url(ep.endpoint)
    is_ollama = endpoint.rstrip("/").lower().endswith("/api/chat")
    if is_ollama:
        body: Dict[str, Any] = {
            "model": ep.model,
            "stream": False,
            "messages": [
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": user_prompt},
            ],
        }
    else:
        body = {
            "model": ep.model,
            "temperature": 0.45,
            "max_tokens": max_tokens,
            "response_format": {"type": "json_object"},
            "messages": [
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": user_prompt},
            ],
        }

    headers = {"Content-Type": "application/json", "Accept": "application/json"}
    if ep.api_key:
        headers["Authorization"] = f"Bearer {ep.api_key}"

    req = urllib.request.Request(
        endpoint,
        data=json.dumps(body, ensure_ascii=False).encode("utf-8"),
        headers=headers,
        method="POST",
    )
    try:
        with _NO_REDIRECT_OPENER.open(req, timeout=ep.timeout_sec) as resp:
            raw = resp.read().decode("utf-8")
    except urllib.error.HTTPError as e:
        detail = e.read().decode("utf-8", errors="ignore")[:300]
        raise RuntimeError(f"LLM HTTP {e.code}: {detail}") from e
    except urllib.error.URLError as e:
        raise RuntimeError(f"LLM network error: {e.reason}") from e

    parsed = json.loads(raw)
    if is_ollama:
        return str(parsed.get("message", {}).get("content", ""))
    choices = parsed.get("choices") or []
    if not choices:
        raise RuntimeError("LLM returned empty choices")
    return str(choices[0].get("message", {}).get("content", ""))


def mock_llm_reply(patch: ReceptivePatch) -> str:
    """Offline deterministic mock for tests and `--mock` dry-runs."""
    return json.dumps(
        {
            "action": "GLOSS",
            "mode": "both",
            "characters": "文理",
            "pinyin": "wén lǐ",
            "source": "《庄子·养生主》 / 《说文解字》",
            "original_quote": "依乎天理，批大郤，导大窾。",
            "snippet": (
                "文 (wén) originally depicts criss-crossing pattern or grain; 理 (lǐ) is the jade-cutter's "
                "vein inside raw stone. Reading your hotspot through 文理 frames structure not as an imposed "
                "grid, but as cleavage lines already sleeping inside the material."
            ),
            "divergence_or_edge": (
                "Zhuangzi's Cook Ding yields wholly to given veins, whereas an active memome also carves new "
                "arrows and tests whether inherited grain still holds."
            ),
            "salience": 0.78,
            "rationale": f"Connects {patch.anchor_title[:60]} to classical grain/pattern ontology.",
        },
        ensure_ascii=False,
    )


# ---- Emission & Crawl Runner ---------------------------------------------------------------


def emit_gloss_to_daemon(
    client: StetSocketClient,
    patch: ReceptivePatch,
    gloss: ValidatedGloss,
    model_name: str,
    *,
    species: str = SPECIES,
    predicate: str = PRED_CHINESE_GLOSS,
    finding_kind: str = FINDING_KIND_CHINESE_GLOSS,
    gene_node_id: Optional[str] = None,
    emit_refractory_ms: int = EMIT_REFRACTORY_HALF_LIFE_MS,
) -> Dict[str, Any]:
    """
    Emit a validated crawler snippet into Stet's memome:
      1. Prefer native `emit_crawler_finding` RPC if the daemon exposes `memome.rs` v8 crawler RPCs.
      2. Fall back cleanly to `propose_node` (`kind = "turn_assistant"`, `status = proposed`,
         `role = "associative"`, `type = <predicate>`), plus a `compilation.compiles_from`
         provenance arrow back to `gene_node_id` when actuated from a memome gene.
    Never mutates human prose or canon edges.
    """
    extra_meta: Dict[str, Any] = {
        "mode": gloss.mode,
        "characters": gloss.characters,
        "pinyin": gloss.pinyin,
        "source": gloss.source,
        "original_quote": gloss.original_quote,
        "divergence_or_edge": gloss.divergence_or_edge,
        "evidence_hash": patch.evidence_hash,
    }
    if gene_node_id:
        extra_meta["actuated_from_gene_id"] = gene_node_id

    native = client.try_call(
        "emit_crawler_finding",
        {
            "species": species,
            "finding_kind": finding_kind,
            "salience": gloss.salience,
            "summary": gloss.formatted_card,
            "anchor_ids": [patch.anchor_id],
            "walk_path": patch.walk_path,
            "model": model_name,
            "extra_meta": extra_meta,
        },
    )
    if native is not None:
        if isinstance(native, dict) and native.get("emitted") is True:
            finding_id = native.get("finding_node_id")
            if gene_node_id and isinstance(finding_id, str) and finding_id:
                client.try_call(
                    "propose_arrow",
                    {
                        "source_id": finding_id,
                        "target_id": gene_node_id,
                        "role": "compilation",
                        "type": "compiles_from",
                        "rationale": f"actuated from crawler gene `{species}` ({gene_node_id[:12]})",
                    },
                )
            # Also mirror refractory cooldown into daemon when actually emitted
            client.try_call(
                "set_memome_flag",
                {
                    "target_id": patch.anchor_id,
                    "species": species,
                    "polarity": "inhibit",
                    "strength": 2.5,
                    "source": "crawler",
                    "reason": f"{species} refractory after raising {gloss.characters}",
                    "ttl_ms": emit_refractory_ms,
                },
            )
        return {"transport": "emit_crawler_finding", "outcome": native}

    proposed_arrows: List[Dict[str, Any]] = [
        {
            "target_id": patch.anchor_id,
            "role": "associative",
            "type": predicate,
            "rationale": f"[{species}] {gloss.characters} ({gloss.pinyin}) — {gloss.rationale}"[:1000],
        }
    ]
    if gene_node_id:
        proposed_arrows.append(
            {
                "target_id": gene_node_id,
                "role": "compilation",
                "type": "compiles_from",
                "rationale": f"actuated from crawler gene `{species}` ({gene_node_id[:12]})",
            }
        )

    proposed = client.call(
        "propose_node",
        {
            "kind": "turn_assistant",
            "content": gloss.formatted_card,
            "model": f"stet-crawler-{species}",
            "proposed_arrows": proposed_arrows,
        },
    )
    return {"transport": "propose_node", "outcome": proposed}


def load_daemon_flags(
    client: StetSocketClient,
    now: int,
    *,
    species: Optional[str] = None,
) -> List[LocalFlag]:
    params: Dict[str, Any] = {"include_expired": False, "limit": 500}
    if species:
        params["species"] = species
    raw = client.try_call("list_memome_flags", params)
    if not isinstance(raw, list):
        return []
    out: List[LocalFlag] = []
    for item in raw:
        if not isinstance(item, dict):
            continue
        out.append(
            LocalFlag(
                target_id=str(item.get("target_id", "")),
                species=str(item.get("species", "*")).lower(),
                polarity=str(item.get("polarity", "promote")),
                strength=float(item.get("strength", 1.0)),
                source=str(item.get("source", "human")),
                mark_kind=str(item.get("mark_kind", "affinity")),
                reason=str(item.get("reason", "")),
                expires_at=int(item["expires_at"]) if item.get("expires_at") is not None else None,
                updated_at=int(item.get("updated_at") or now),
            )
        )
    return out


def fetch_graph_from_daemon(
    client: StetSocketClient,
    state: WenStateStore,
    now: int,
    topic: Optional[str] = None,
    *,
    load_all_species_flags: bool = False,
) -> Tuple[MemomeGraph, Optional[List[str]]]:
    """
    Fetch readable graph from the live Stet daemon.
    - When `topic` is set, uses fast indexed `search_field` + `get_node_subgraph` (<1s!).
    - Otherwise fetches a bounded console `field_state` snapshot (`scope: "console"`, up to 2000 nodes/arrows).
    """
    if load_all_species_flags:
        flags = load_daemon_flags(client, now, species=None)
        filter_species: Optional[str] = None
    else:
        flags = state.local_flags(now) + load_daemon_flags(client, now, species=state.species)
        filter_species = state.species

    if topic:
        sr = client.call("search_field", {"query": topic, "limit": 12, "min_score": 0.05})
        items = sr.get("items") or sr.get("hits") or sr.get("results") or []
        seed_ids: List[str] = []
        raw_nodes: Dict[str, Dict[str, Any]] = {}
        raw_arrows: Dict[str, Dict[str, Any]] = {}
        for item in items[:10]:
            node_obj = item.get("node") if isinstance(item, dict) else None
            if isinstance(node_obj, dict) and node_obj.get("id"):
                nid = str(node_obj["id"])
                raw_nodes[nid] = node_obj
            else:
                nid = str(item.get("node_id") or item.get("id") or "")
            if nid and nid not in seed_ids:
                seed_ids.append(nid)
        if seed_ids:
            walk = client.try_call("walk_arrows", {"seed_ids": seed_ids[:10], "limit": 60, "min_score": 0.005})
            if isinstance(walk, dict):
                for wn in walk.get("nodes") or []:
                    nobj = wn.get("node") if isinstance(wn, dict) and isinstance(wn.get("node"), dict) else wn
                    if isinstance(nobj, dict) and nobj.get("id"):
                        raw_nodes[str(nobj["id"])] = nobj
                for a in walk.get("arrows") or []:
                    if isinstance(a, dict) and a.get("id"):
                        raw_arrows[str(a["id"])] = a
            # Also hydrate immediate subgraph of top 3 seeds to capture incident tagged_with / contains
            for sid in seed_ids[:3]:
                sub = client.try_call("get_node_subgraph", {"content_node_id": sid})
                if isinstance(sub, dict):
                    nobj = sub.get("node")
                    if isinstance(nobj, dict) and nobj.get("id"):
                        raw_nodes[str(nobj["id"])] = nobj
                    for sa in sub.get("arrows") or []:
                        aobj = sa.get("arrow") if isinstance(sa, dict) and isinstance(sa.get("arrow"), dict) else sa
                        if isinstance(aobj, dict) and aobj.get("id"):
                            raw_arrows[str(aobj["id"])] = aobj
        graph = build_memome_graph(
            list(raw_nodes.values()), list(raw_arrows.values()), flags, now, species=filter_species
        )
        return graph, [sid for sid in seed_ids if sid in graph.nodes]

    fs = client.call(
        "field_state",
        {
            "scope": "console",
            "include_dsh_turns": True,
            "readable_only": True,
            "node_limit": 2000,
            "arrow_limit": 2000,
        },
    )
    if fs.get("scoped") == "console" and fs.get("readable_only") is not True:
        raise RuntimeError(
            "running stet-vaultd does not support readable_only console field_state; "
            "rebuild/restart stet-vaultd or pass --topic so vault_only closure cannot be truncated"
        )
    graph = build_memome_graph(
        fs.get("nodes") or [], fs.get("arrows") or [], flags, now, species=filter_species
    )
    return graph, None


def check_species_inbox_unread(
    client: Optional[StetSocketClient],
    species: str,
) -> Optional[int]:
    """Return distinct unread/surfaced findings for `species` via `get_subconscious_inbox`, or None if unavailable."""
    if client is None:
        return None
    sp = (species or "").strip().lower()
    if not sp:
        return None
    resp = client.try_call("get_subconscious_inbox", {"species": sp, "limit": 200})
    if not isinstance(resp, dict):
        return None
    items = resp.get("items")
    if not isinstance(items, list):
        return None
    finding_ids = {
        str(it.get("finding_node_id"))
        for it in items
        if isinstance(it, dict)
        and it.get("finding_node_id")
        and it.get("inbox_state") in ("unread", "surfaced")
    }
    return len(finding_ids)


def run_crawl(
    graph: MemomeGraph,
    state: WenStateStore,
    llm_call: Callable[[str, str], str],
    model_name: str,
    steps: int = 4,
    focus: str = "all",
    walk_hops: int = 1,
    beta: float = 1.35,
    seed: Optional[int] = None,
    topic_seeds: Optional[List[str]] = None,
    emit: bool = False,
    update_cooldowns: bool = False,
    client: Optional[StetSocketClient] = None,
    patch_max_nodes: int = DEFAULT_PATCH_MAX_NODES,
    patch_max_chars: int = DEFAULT_PATCH_MAX_CHARS,
    lang: str = "en",
    *,
    species: str = SPECIES,
    predicate: str = PRED_CHINESE_GLOSS,
    finding_kind: str = FINDING_KIND_CHINESE_GLOSS,
    gene_node_id: Optional[str] = None,
    system_prompt_override: Optional[str] = None,
    stratum_cycle_override: Optional[Sequence[str]] = None,
    require_cjk: bool = True,
    min_salience: float = MIN_GLOSS_SALIENCE,
    max_card_chars: int = MAX_CARD_CHARS,
    banned_cliches: Sequence[str] = BANNED_CLICHES,
    emit_refractory_ms: int = EMIT_REFRACTORY_HALF_LIFE_MS,
    noop_refractory_ms: int = NOOP_REFRACTORY_HALF_LIFE_MS,
) -> Dict[str, Any]:
    """Run `steps` hotspot-biased Markov steps and return structured crawl report."""
    now = now_ms()
    inbox_unread: Optional[int] = None
    if emit and client is not None:
        inbox_unread = check_species_inbox_unread(client, species)
        if inbox_unread is not None and inbox_unread >= MAX_UNREAD_PER_SPECIES:
            return {
                "species": species,
                "gene_node_id": gene_node_id,
                "predicate": predicate,
                "model": model_name,
                "emit": emit,
                "status": "paused_inbox_full",
                "paused_inbox_full": True,
                "inbox_unread": inbox_unread,
                "inbox_cap": MAX_UNREAD_PER_SPECIES,
                "reason": (
                    f"inbox full ({inbox_unread}/{MAX_UNREAD_PER_SPECIES} unread for species `{species}`); "
                    "triage in DSH Stet › Memome or `stet drone list`"
                ),
                "steps_attempted": 0,
                "glosses_generated": 0,
                "emitted_count": 0,
                "graph_readable_nodes": len(graph.nodes),
                "graph_active_arrows": len(graph.arrows),
                "insulated_hubs": len(graph.insulated_ids),
                "results": [],
            }
        if inbox_unread is not None:
            steps = min(steps, max(1, MAX_UNREAD_PER_SPECIES - inbox_unread))

    rng = random.Random(seed if seed is not None else now)
    sys_prompt = system_prompt_override.strip() if system_prompt_override else build_system_prompt(lang)
    visited_this_run: Set[str] = set()
    visited_title_tokens: List[Set[str]] = []
    essay_dampening: Dict[str, float] = {}
    cluster_dampened_ids: Set[str] = set()
    avoid_chars = state.recent_characters()
    avoid_sources = state.recent_sources()

    # Deterministic stratum rotation when focus == "all" so every multi-step crawl
    # roams across #memes, major essays, and recent active prompts
    stratum_cycle = list(stratum_cycle_override) if stratum_cycle_override else ["meme", "essay", "prompt", "essay", "meme", "prompt"]

    step_reports: List[Dict[str, Any]] = []
    emitted_count = 0
    gloss_count = 0

    topic_seed_set = set(topic_seeds or [])
    for step_idx in range(1, steps + 1):
        candidates = score_hotspots(
            graph,
            state,
            now,
            focus=focus,
            essay_dampening=essay_dampening,
            topic_seed_set=topic_seed_set,
        )
        # Filter out anchors already landed on in this run, and dampen visited neighborhoods/draft families
        pool: List[HotspotCandidate] = []
        for c in candidates:
            if c.node_id in visited_this_run:
                continue
            mult = 1.0
            if c.node_id in cluster_dampened_ids:
                mult *= 0.12
            ctoks = token_set(c.title)
            if ctoks and any(jaccard(ctoks, prev) >= 0.40 for prev in visited_title_tokens):
                mult *= 0.15
            if mult < 1.0:
                c = HotspotCandidate(**{**c.__dict__, "score": round(c.score * mult, 4)})
            pool.append(c)
        if not pool:
            break
        pool.sort(key=lambda c: (c.score, c.node_id), reverse=True)

        # Choose seed: topic seeds (if focused on a topic), else stratum-rotated hotspot sampling
        chosen_seed: HotspotCandidate
        if topic_seeds:
            matching = [c for c in pool if c.node_id in topic_seeds]
            top_pool = matching[:12] if matching else pool[:24]
            chosen_seed = sample_weighted(top_pool, [max(c.score, 0.01) ** beta for c in top_pool], rng)
        elif focus == "all":
            by_stratum: Dict[str, List[HotspotCandidate]] = defaultdict(list)
            for c in pool:
                if len(by_stratum[c.stratum]) < 30:
                    by_stratum[c.stratum].append(c)
            preferred = stratum_cycle[(step_idx - 1) % len(stratum_cycle)]
            if by_stratum.get(preferred):
                top_pool = by_stratum[preferred]
            else:
                avail = [v for v in by_stratum.values() if v]
                top_pool = avail[0]
            chosen_seed = sample_weighted(top_pool, [max(c.score, 0.01) ** beta for c in top_pool], rng)
        else:
            top_pool = pool[:40]
            chosen_seed = sample_weighted(top_pool, [max(c.score, 0.01) ** beta for c in top_pool], rng)

        landing_id, walk_path = markov_walk_from_seed(
            graph=graph,
            seed_id=chosen_seed.node_id,
            state=state,
            now=now,
            hops=walk_hops,
            rng=rng,
            visited_this_run=visited_this_run,
        )
        visited_this_run.add(chosen_seed.node_id)
        visited_this_run.add(landing_id)
        visited_title_tokens.append(token_set(chosen_seed.title))
        root_id = graph.parent_of.get(landing_id, landing_id)
        essay_dampening[root_id] = essay_dampening.get(root_id, 1.0) * 0.15
        # Dampen direct 1-hop neighbors of the visited locus so consecutive steps jump across domains
        for a in list(graph.out_edges.get(landing_id, ())) + list(graph.in_edges.get(landing_id, ())):
            s_id = str(a.get("source_id", ""))
            d_id = str(a.get("target_id", ""))
            other = d_id if s_id == landing_id else s_id
            if other not in graph.insulated_ids:
                cluster_dampened_ids.add(other)
        # If landing was an essay root, dampen memes tagged by its children too
        for cid in graph.children.get(landing_id, ())[:40]:
            for a in graph.out_edges.get(cid, ()):
                if a.get("type") == "tagged_with":
                    tid = str(a.get("target_id", ""))
                    if tid not in graph.insulated_ids:
                        cluster_dampened_ids.add(tid)

        patch = dilate_receptive_patch(
            graph,
            landing_id,
            walk_path,
            max_nodes=patch_max_nodes,
            max_chars=patch_max_chars,
        )
        gate_ok, gate_reason = passes_pause_release_gate(patch)
        if not gate_ok:
            if emit or update_cooldowns:
                state.record_visit(landing_id, emitted=False, now=now, half_life_ms=noop_refractory_ms)
            step_reports.append(
                {
                    "step": step_idx,
                    "status": "gate_skipped",
                    "reason": gate_reason,
                    "seed_id": chosen_seed.node_id,
                    "seed_score": chosen_seed.score,
                    "anchor_id": patch.anchor_id,
                    "anchor_kind": patch.anchor_kind,
                    "anchor_title": patch.anchor_title,
                    "walk_path": walk_path,
                }
            )
            continue

        user_prompt = build_user_prompt(patch, avoid_chars, avoid_sources)
        try:
            raw_reply = llm_call(sys_prompt, user_prompt)
        except Exception as e:
            step_reports.append(
                {
                    "step": step_idx,
                    "status": "llm_error",
                    "reason": str(e),
                    "anchor_id": patch.anchor_id,
                    "anchor_title": patch.anchor_title,
                    "walk_path": walk_path,
                }
            )
            continue

        gloss, reject_reason = validate_wen_reply(
            raw_reply,
            avoid_characters=avoid_chars,
            require_cjk=require_cjk,
            min_salience=min_salience,
            max_card_chars=max_card_chars,
            banned_cliches=banned_cliches,
        )
        if gloss is None:
            if emit or update_cooldowns:
                state.record_visit(landing_id, emitted=False, now=now, half_life_ms=noop_refractory_ms)
            step_reports.append(
                {
                    "step": step_idx,
                    "status": "no_op",
                    "reason": reject_reason,
                    "seed_id": chosen_seed.node_id,
                    "seed_score": chosen_seed.score,
                    "anchor_id": patch.anchor_id,
                    "anchor_kind": patch.anchor_kind,
                    "anchor_title": patch.anchor_title,
                    "walk_path": walk_path,
                }
            )
            continue

        gloss_count += 1
        avoid_chars.append(gloss.characters)
        if gloss.source:
            avoid_sources.append(gloss.source)

        dedup_key = hashlib.sha256(
            f"{species}.gloss.v1\0{patch.anchor_id}\0{gloss.characters}".encode("utf-8")
        ).hexdigest()[:24]

        emit_info: Optional[Dict[str, Any]] = None
        status = "dry_run"
        if emit:
            if state.has_dedup_key(dedup_key):
                status = "deduplicated"
            elif client is not None:
                try:
                    emit_info = emit_gloss_to_daemon(
                        client,
                        patch,
                        gloss,
                        model_name,
                        species=species,
                        predicate=predicate,
                        finding_kind=finding_kind,
                        gene_node_id=gene_node_id,
                        emit_refractory_ms=emit_refractory_ms,
                    )
                    outcome = emit_info.get("outcome") if isinstance(emit_info, dict) else None
                    is_native = isinstance(emit_info, dict) and emit_info.get("transport") == "emit_crawler_finding"
                    if is_native and isinstance(outcome, dict) and outcome.get("emitted") is not True:
                        if outcome.get("deduplicated"):
                            status = "deduplicated"
                        elif outcome.get("capped"):
                            status = "capped"
                        else:
                            status = "not_emitted"
                    else:
                        status = "emitted"
                        emitted_count += 1
                        state.record_visit(landing_id, emitted=True, now=now, half_life_ms=emit_refractory_ms)
                        log_entry = {
                            "ts": now,
                            "species": species,
                            "gene_node_id": gene_node_id,
                            "anchor_id": patch.anchor_id,
                            "anchor_kind": patch.anchor_kind,
                            "anchor_title": patch.anchor_title,
                            "walk_path": walk_path,
                            "mode": gloss.mode,
                            "characters": gloss.characters,
                            "pinyin": gloss.pinyin,
                            "source": gloss.source,
                            "original_quote": gloss.original_quote,
                            "snippet": gloss.snippet,
                            "divergence_or_edge": gloss.divergence_or_edge,
                            "salience": gloss.salience,
                            "card": gloss.formatted_card,
                            "transport": emit_info.get("transport"),
                        }
                        state.record_emission(dedup_key, gloss.characters, gloss.source, log_entry)
                        state.append_log(log_entry)
                        state.save()
                except Exception as e:
                    status = "emit_error"
                    emit_info = {"error": str(e)}
        elif update_cooldowns:
            state.record_visit(landing_id, emitted=True, now=now, half_life_ms=emit_refractory_ms)

        step_reports.append(
            {
                "step": step_idx,
                "status": status,
                "seed_id": chosen_seed.node_id,
                "seed_score": chosen_seed.score,
                "seed_stratum": chosen_seed.stratum,
                "anchor_id": patch.anchor_id,
                "anchor_kind": patch.anchor_kind,
                "anchor_title": patch.anchor_title,
                "essay_context": patch.essay_context,
                "walk_path": walk_path,
                "patch_chars": patch.total_chars,
                "evidence_hash": patch.evidence_hash,
                "gloss": {
                    "mode": gloss.mode,
                    "characters": gloss.characters,
                    "pinyin": gloss.pinyin,
                    "source": gloss.source,
                    "original_quote": gloss.original_quote,
                    "snippet": gloss.snippet,
                    "divergence_or_edge": gloss.divergence_or_edge,
                    "salience": gloss.salience,
                    "rationale": gloss.rationale,
                    "card": gloss.formatted_card,
                },
                "emit": emit_info,
            }
        )
        if emit and (
            status == "capped"
            or (inbox_unread is not None and inbox_unread + emitted_count >= MAX_UNREAD_PER_SPECIES)
        ):
            break

    if emit or update_cooldowns:
        state.save()

    return {
        "species": species,
        "gene_node_id": gene_node_id,
        "predicate": predicate,
        "model": model_name,
        "emit": emit,
        "steps_attempted": len(step_reports),
        "glosses_generated": gloss_count,
        "emitted_count": emitted_count,
        "graph_readable_nodes": len(graph.nodes),
        "graph_active_arrows": len(graph.arrows),
        "insulated_hubs": len(graph.insulated_ids),
        "results": step_reports,
    }


# ---- CLI Presentation & Entrypoint ---------------------------------------------------------


def print_crawl_pretty(report: Dict[str, Any]) -> None:
    if report.get("paused_inbox_full") or report.get("status") == "paused_inbox_full":
        sp = report.get("species", SPECIES)
        print(f"{sp} memome crawler — PAUSED: {report.get('reason', 'inbox full')}\n")
        return
    mode_lbl = "EMIT (writing proposed arrows)" if report["emit"] else "DRY-RUN (preview only; pass --emit to anchor)"
    print(
        f"wen (文) memome crawler — {mode_lbl}\n"
        f"graph: {report['graph_readable_nodes']} readable nodes, "
        f"{report['graph_active_arrows']} active arrows, "
        f"{report['insulated_hubs']} insulated noise hubs | model: {report['model']}\n"
    )
    for r in report["results"]:
        st = r["status"]
        anchor = r.get("anchor_title", "")
        aid = r.get("anchor_id", "")[:12]
        kind = r.get("anchor_kind", "")
        hops = len(r.get("walk_path") or []) - 1
        print(f"── Step {r['step']} [{st}] ({kind} {aid}, walk_hops={max(0, hops)}) ──")
        print(f"   Hotspot: {anchor}")
        if r.get("essay_context"):
            print(f"   Essay:   {r['essay_context']}")
        if "gloss" in r:
            g = r["gloss"]
            print(f"   Salience: {g['salience']:.2f} | Rationale: {g['rationale']}")
            print()
            for ln in g["card"].splitlines():
                print(f"   {ln}")
            if r.get("emit"):
                print(f"\n   Anchored via: {r['emit'].get('transport')}")
        else:
            print(f"   Skipped: {r.get('reason', '')}")
        print()


def build_arg_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="wen",
        description="wen (文) — Stet memome crawler raising classical Chinese thought & character marginalia on hotspots",
    )
    p.add_argument("--socket", type=Path, default=default_socket_path(), help="Path to stet daemon vault.sock")
    p.add_argument("--state-dir", type=Path, default=default_state_dir(), help="Directory for refractory state & flags")
    p.add_argument("--json", action="store_true", help="Emit machine-readable JSON")

    sub = p.add_subparsers(dest="cmd", required=True)

    p_hot = sub.add_parser("hotspots", help="Inspect top ranked memome hotspots")
    p_hot.add_argument("--limit", type=int, default=20, help="Number of hotspots to show")
    p_hot.add_argument("--focus", choices=["all", "memes", "essays", "prompts"], default="all")

    p_crawl = sub.add_parser("crawl", help="Walk memome hotspots and raise Chinese thought / character snippets")
    p_crawl.add_argument("--steps", type=int, default=4, help="Number of hotspot walk steps")
    p_crawl.add_argument("--focus", choices=["all", "memes", "essays", "prompts"], default="all")
    p_crawl.add_argument("--topic", type=str, default=None, help="Jump directly to a topic neighborhood via search_field")
    p_crawl.add_argument("--walk-hops", type=int, default=1, help="Markov walk hops per seed (default 1)")
    p_crawl.add_argument("--beta", type=float, default=1.35, help="Hotspot gravity exponent (higher = hotter seeds)")
    p_crawl.add_argument("--seed", type=int, default=None, help="Deterministic RNG seed")
    p_crawl.add_argument("--emit", action="store_true", help="Anchor accepted snippets into the live Stet memome")
    p_crawl.add_argument("--update-cooldowns", action="store_true", help="Record refractory cooldowns even in dry-run")
    p_crawl.add_argument("--endpoint", type=str, default=None, help="Override LLM chat endpoint URL")
    p_crawl.add_argument("--model", type=str, default=None, help="Override LLM model route")
    p_crawl.add_argument("--api-key-env", type=str, default=None, help="Override env var holding API key")
    p_crawl.add_argument("--lang", choices=["en", "zh"], default="en", help="Commentary language (default: en with Chinese quotes/chars)")
    p_crawl.add_argument("--mock", action="store_true", help="Use offline mock glossator (no network call)")

    p_prom = sub.add_parser("promote", help="Plant a human epigenetic promote flag for `wen` on a target ID")
    p_prom.add_argument("target_id", type=str)
    p_prom.add_argument("--strength", type=float, default=3.0)
    p_prom.add_argument("--reason", type=str, default="human hotspot boost")

    p_inh = sub.add_parser("inhibit", help="Plant a human epigenetic inhibit flag (soft or --hard) for `wen`")
    p_inh.add_argument("target_id", type=str)
    p_inh.add_argument("--hard", action="store_true", help="Hard-silence (strength=6.0)")
    p_inh.add_argument("--strength", type=float, default=2.5)
    p_inh.add_argument("--reason", type=str, default="human inhibit")

    p_un = sub.add_parser("unflag", help="Remove local human epigenetic flags on a target ID")
    p_un.add_argument("target_id", type=str)

    p_hist = sub.add_parser("history", help="Show recently raised snippets and active cooldowns")
    p_hist.add_argument("--limit", type=int, default=15)

    return p


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = build_arg_parser().parse_args(argv)
    state = WenStateStore(args.state_dir)

    if args.cmd == "promote":
        row = state.set_human_flag(args.target_id, "promote", args.strength, args.reason)
        if args.socket.exists():
            StetSocketClient(args.socket).try_call(
                "set_memome_flag",
                {
                    "target_id": args.target_id,
                    "species": SPECIES,
                    "polarity": "promote",
                    "strength": args.strength,
                    "source": "human",
                    "reason": args.reason,
                },
            )
        print(json.dumps(row, ensure_ascii=False, indent=2) if args.json else f"Promoted {args.target_id} for wen (strength={row['strength']}).")
        return 0

    if args.cmd == "inhibit":
        strength = 6.0 if args.hard else args.strength
        row = state.set_human_flag(args.target_id, "inhibit", strength, args.reason)
        if args.socket.exists():
            StetSocketClient(args.socket).try_call(
                "set_memome_flag",
                {
                    "target_id": args.target_id,
                    "species": SPECIES,
                    "polarity": "inhibit",
                    "strength": strength,
                    "source": "human",
                    "reason": args.reason,
                },
            )
        kind_s = "hard-silenced" if args.hard else f"inhibited (strength={row['strength']})"
        print(json.dumps(row, ensure_ascii=False, indent=2) if args.json else f"{kind_s} {args.target_id} for wen.")
        return 0

    if args.cmd == "unflag":
        n = state.clear_human_flag(args.target_id)
        if args.socket.exists():
            StetSocketClient(args.socket).try_call(
                "clear_memome_flag", {"target_id": args.target_id, "species": SPECIES, "source": "human"}
            )
        print(json.dumps({"cleared": n}) if args.json else f"Cleared {n} local flag(s) on {args.target_id}.")
        return 0

    if args.cmd == "history":
        hist = state.state.get("history", [])[-args.limit :]
        if args.json:
            print(json.dumps({"history": hist, "active_cooldowns": len(state.state.get("cooldowns", {}))}, ensure_ascii=False, indent=2))
        else:
            if not hist:
                print("No emitted wen snippets recorded yet.")
            for item in reversed(hist):
                print(f"[{item.get('characters')}] ({item.get('pinyin')}) on {item.get('anchor_title')}")
                print(item.get("card", ""))
                print()
        return 0

    if not args.socket.exists():
        print(f"error: stet daemon socket not found at {args.socket}", file=sys.stderr)
        return 2

    client = StetSocketClient(args.socket)
    now = now_ms()

    if args.cmd == "hotspots":
        graph, _ = fetch_graph_from_daemon(client, state, now, topic=None)
        cands = score_hotspots(graph, state, now, focus=args.focus)[: args.limit]
        if args.json:
            print(
                json.dumps(
                    {
                        "readable_nodes": len(graph.nodes),
                        "active_arrows": len(graph.arrows),
                        "insulated_hubs": len(graph.insulated_ids),
                        "hotspots": [c.__dict__ for c in cands],
                    },
                    ensure_ascii=False,
                    indent=2,
                )
            )
        else:
            print(
                f"Top {len(cands)} memome hotspots for wen (文) "
                f"[{len(graph.nodes)} readable nodes, {len(graph.insulated_ids)} insulated noise hubs]:\n"
            )
            for i, c in enumerate(cands, 1):
                print(
                    f"{i:2d}. [{c.score:5.2f}] ({c.stratum:6s} {c.node_id[:10]}) "
                    f"str={c.struct_score:.1f} rec={c.recency_score:.1f} ten={c.tension_score:.1f} "
                    f"epi={c.epigenetic_mult:.1f} ref={c.refractory_mult:.2f} | {c.title}"
                )
        return 0

    if args.cmd == "crawl":
        graph, topic_seeds = fetch_graph_from_daemon(client, state, now, topic=args.topic)
        if args.mock:
            model_name = "mock-wen"

            def _llm(_sys: str, user: str) -> str:
                title_line = user.splitlines()[0] if user else "anchor"
                return mock_llm_reply(
                    ReceptivePatch(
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
            ep = resolve_llm_endpoint(
                client,
                endpoint_override=args.endpoint,
                model_override=args.model,
                api_key_env_override=args.api_key_env,
            )
            if not ep.api_key and not is_verified_loopback_http(ep.endpoint):
                print(
                    "error: no API key found for remote LLM endpoint (set DEEPSEEK_API_KEY or pass --mock)",
                    file=sys.stderr,
                )
                return 2
            model_name = ep.model

            def _llm(sys_p: str, usr_p: str) -> str:
                return call_chat_completion(ep, sys_p, usr_p)

        report = run_crawl(
            graph=graph,
            state=state,
            llm_call=_llm,
            model_name=model_name,
            steps=max(1, args.steps),
            focus=args.focus,
            walk_hops=max(0, args.walk_hops),
            beta=args.beta,
            seed=args.seed,
            topic_seeds=topic_seeds,
            emit=args.emit,
            update_cooldowns=args.update_cooldowns,
            client=client if args.emit else None,
            lang=args.lang,
        )
        if args.json:
            print(json.dumps(report, ensure_ascii=False, indent=2))
        else:
            print_crawl_pretty(report)
        return 0

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
