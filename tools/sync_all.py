#!/usr/bin/env python3
"""Universal incremental auto-ingest sync for Stet (`tools/sync_all.py`).

Incrementally harvests un-ingested conversations and notes from up to 8 local sources:
  1. Antigravity (`agy`)  : ~/.gemini/antigravity/brain/*/.system_generated/logs/transcript.jsonl
  2. Hermes               : ~/.hermes/state.db
  3. Z.ai (`ZCode`)       : ~/.zcode/cli/db/db.sqlite (top-level sessions only, `parent_id IS NULL`)
  4. Grok                 : ~/.grok/sessions/**/chat_history.jsonl
  5. Claude Code          : ~/.claude/projects/**/*.jsonl (skips `isSidechain` subagents)
  6. Codex                : ~/.codex/sessions/**/*.jsonl (skips developer/system/boilerplate frames)
  7. Cursor               : ~/Library/Application Support/Cursor/User/globalStorage/state.vscdb (`isSubagent=0`)
  8. Obsidian             : $STET_OBSIDIAN_DIR or --obsidian-dir (opt-in; native `stet ingest --format markdown`)

Provenance guarantees (enforced natively by compiled Rust `stet`):
  - User turns -> `NodeKind::TurnUser`, signed by root human actor (`provenance_role="human"`).
  - Assistant final replies -> `NodeKind::TurnAssistant`, signed by derived `AuthorRole::Bot`
    (`provenance_role="bot"`, isolated from human Author Taste Profile and human `live_canon`).
  - Content-addressed RFC 8785 JCS idempotency prevents duplicates even if re-run from scratch.
  - All source SQLite databases are opened strictly read-only (`?mode=ro`) with non-blocking lock safety.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import fcntl
import glob
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import time
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple

_RELEASE_STET = Path(os.path.expanduser("~/.stet/bin/stet"))
_DEBUG_STET = Path(__file__).resolve().parent.parent / "target/debug/stet"
STET_BIN = Path(os.environ.get("STET_BIN", str(_RELEASE_STET if _RELEASE_STET.is_file() else _DEBUG_STET)))

def _default_vault_dir() -> Path:
    stet_home = Path(os.path.expanduser(os.environ.get("STET_HOME", "~/.stet")))
    dsh_web = Path(os.path.expanduser("~/.dsh/profiles/web/stet"))
    if (stet_home / "vault.db").is_file():
        return stet_home
    if (dsh_web / "vault.db").is_file():
        return dsh_web
    return stet_home

_DEFAULT_VAULT_DIR = _default_vault_dir()
VAULT_DB = Path(os.environ.get("STET_VAULT_DB", str(_DEFAULT_VAULT_DIR / "vault.db")))
VAULT_KEY = Path(os.environ.get("STET_VAULT_KEY_FILE", str(_DEFAULT_VAULT_DIR / "vault.key")))
_RAW_OBSIDIAN_DIR = os.environ.get("STET_OBSIDIAN_DIR", "").strip()
OBSIDIAN_DIR: Optional[Path] = Path(os.path.expanduser(_RAW_OBSIDIAN_DIR)) if _RAW_OBSIDIAN_DIR else None
STATE_FILE = Path(os.path.expanduser("~/.stet/sync_state.json"))
LOCK_FILE = Path(os.path.expanduser("~/.stet/sync_all.lock"))

ALL_SOURCES = ("agy", "hermes", "zcode", "grok", "claude", "codex", "cursor", "obsidian")

MIN_USER_CHARS = 1
MAX_USER_CHARS = 12_000
MAX_ASST_CHARS = 8_000
BATCH_SIZE = 500 if _RELEASE_STET.is_file() else 100

SYSTEM_PREFIXES = (
    "<SYSTEM_MESSAGE>",
    "<CONTEXT_SUMMARY>",
    "<permissions instructions>",
    "<recommended_plugins>",
    "<environment_context>",
    "<user_info>",
    "<system-reminder>",
    "<turn_aborted>",
    "<INSTRUCTIONS>",
    "# AGENTS.md instructions",
    "<collaboration_mode>",
    "<task-notification>",
    "<codex_delegation>",
    "<heartbeat>",
    "<local-command-",
    "<command-name>",
    "Base directory for this skill:",
    "The TodoWrite tool hasn't been used",
    "[SYSTEM NOTIFICATION",
    "[INTERNAL NOTIFICATION",
    "[IMPORTANT: Background process",
    "[OUT-OF-BAND USER MESSAGE",
    "Warning: apply_patch was requested",
    "Your response above was cut off mid-stream",
    "[Request interrupted by user",
    "This session is being continued from a previous conversation",
)


def parse_ts_ms(val: Any) -> Optional[int]:
    if val is None:
        return None
    if isinstance(val, (int, float)):
        if val <= 0:
            return None
        return int(val * 1000) if val < 100_000_000_000 else int(val)
    if isinstance(val, str):
        s = val.strip()
        if not s:
            return None
        if s.isdigit():
            n = int(s)
            return n * 1000 if n < 100_000_000_000 else n
        try:
            iso = s.replace("Z", "+00:00")
            # Python 3.9 `fromisoformat` requires 0, 3, or 6 fractional digits (rejects nanoseconds / 1-2/4-5 digits).
            iso = re.sub(r"\.(\d+)", lambda m: "." + m.group(1)[:6].ljust(6, "0"), iso)
            dt = datetime.fromisoformat(iso)
            if dt.tzinfo is None:
                dt = dt.replace(tzinfo=timezone.utc)
            return int(dt.timestamp() * 1000)
        except Exception:
            return None
    return None


def unwrap_tag(text: str, tag: str) -> Optional[str]:
    open_t = f"<{tag}>"
    close_t = f"</{tag}>"
    idx = text.find(open_t)
    if idx == -1:
        return None
    after = text[idx + len(open_t) :]
    end = after.find(close_t)
    body = after[:end] if end != -1 else after
    return body.strip() or None


def clean_user_text(raw: str) -> Optional[str]:
    txt = (raw or "").strip()
    if not txt:
        return None
    # Unwrap Antigravity <USER_REQUEST>, Grok <user_query>, and Codex VSCode wrapper cleanly
    for tag in ("USER_REQUEST", "user_query"):
        unwrapped = unwrap_tag(txt, tag)
        if unwrapped is not None:
            txt = unwrapped
            break
    for codex_hdr in ("## My request for Codex:", "## My request:"):
        if codex_hdr in txt:
            txt = txt.split(codex_hdr, 1)[1].strip()
            break
    if txt.startswith("# Files mentioned by the user:") and "\n\n" in txt:
        # Strip auto-attached Codex clipboard/file manifest prefix when followed by actual request
        parts = txt.split("\n\n")
        non_manifest = [p for p in parts if not p.startswith(("# Files mentioned by the user:", "## codex-clipboard-"))]
        if non_manifest:
            txt = "\n\n".join(non_manifest).strip()
        else:
            return None
    for pref in SYSTEM_PREFIXES:
        if txt.startswith(pref):
            return None
    if len(txt) < MIN_USER_CHARS or len(txt) > MAX_USER_CHARS:
        return None
    low = txt.lower().rstrip(".!?")
    if low.startswith(("reply with exactly:", "respond with exactly:", "output exactly:")):
        return None
    return txt


def clean_assistant_text(raw: str) -> Optional[str]:
    txt = (raw or "").strip()
    if not txt or len(txt) < 15:
        return None
    for pref in SYSTEM_PREFIXES:
        if txt.startswith(pref):
            return None
    if len(txt) > MAX_ASST_CHARS:
        txt = txt[:MAX_ASST_CHARS].rstrip() + "\n...[truncated]"
    return txt


def extract_text_from_blocks(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts: List[str] = []
        for item in content:
            if isinstance(item, str):
                parts.append(item)
            elif isinstance(item, dict):
                t = item.get("type")
                if t in ("text", "input_text", "output_text"):
                    s = item.get("text")
                    if isinstance(s, str) and s.strip():
                        parts.append(s)
        return "\n".join(parts)
    return ""


def _parse_voice_role(raw: str) -> Optional[str]:
    low = (raw or "").strip().lower()
    if low in ("role_user", "user", "human"):
        return "user"
    if low in ("role_voice", "talker", "voice", "assistant", "model", "role_model", "bot"):
        return "assistant"
    return None


def _unquote_voice_utterance(raw: str) -> Optional[str]:
    s = (raw or "").strip()
    if not s:
        return None
    if len(s) >= 2 and s[0] == '"' and s[-1] == '"':
        try:
            unq = json.loads(s)
            if isinstance(unq, str):
                s = unq.strip()
                return s or None
        except Exception:
            pass
        s = s[1:-1].strip()
        return s or None
    return s


def _floor_sec_ms(ts_ms: Optional[int]) -> Optional[int]:
    if ts_ms is None:
        return None
    return (ts_ms // 1000) * 1000


def extract_agy_voice_call_context(raw: str) -> List[Tuple[str, str, Optional[int], str]]:
    """Strictly parse `<voice_call_context>` from a real Antigravity system delivery."""
    txt = (raw or "").strip()
    if not txt:
        return []
    body_start: Optional[int] = None
    if txt.startswith("<voice_call_context>"):
        body_start = 0
    else:
        for line in txt.splitlines():
            lt = line.strip()
            if lt.startswith("[Message]"):
                if "sender=system" in lt.split() and "content=<voice_call_context>" in lt:
                    pos = txt.find("<voice_call_context>")
                    if pos != -1:
                        body_start = pos
                # Inspect only the first `[Message]` header so echoed task logs never match.
                break
    if body_start is None:
        return []

    out: List[Tuple[str, str, Optional[int], str]] = []
    cursor = txt[body_start:]
    open_tag = "<voice_call_context>"
    close_tag = "</voice_call_context>"
    while True:
        idx = cursor.find(open_tag)
        if idx == -1:
            break
        after = cursor[idx + len(open_tag) :]
        end = after.find(close_tag)
        block = after[:end] if end != -1 else after
        cursor = after[end + len(close_tag) :] if end != -1 else ""
        for line in block.splitlines():
            lt = line.strip()
            if not lt.startswith("[") or "]" not in lt:
                continue
            close_b = lt.find("]")
            ts_ms = _floor_sec_ms(parse_ts_ms(lt[1:close_b]))
            rest = lt[close_b + 1 :].lstrip()
            if ":" not in rest:
                continue
            speaker, utt_raw = rest.split(":", 1)
            role = _parse_voice_role(speaker)
            if not role:
                continue
            utt = _unquote_voice_utterance(utt_raw)
            if utt:
                out.append((role, utt, ts_ms, "voice"))
    return out


def extract_agy_voice_chat_file(path: Path) -> List[Tuple[str, str, Optional[int], str]]:
    """Parse structured `~/.gemini/antigravity/voice_chats/<conv_id>.json` utterances."""
    try:
        data = json.loads(path.read_text(encoding="utf-8", errors="ignore"))
    except Exception:
        return []
    if not isinstance(data, dict) or not isinstance(data.get("chats"), list):
        return []
    out: List[Tuple[str, str, Optional[int], str]] = []
    for chat in data["chats"]:
        if not isinstance(chat, dict):
            continue
        fallback_ts = _floor_sec_ms(parse_ts_ms(chat.get("startedAt")))
        for line in chat.get("lines") or []:
            if not isinstance(line, dict):
                continue
            role = _parse_voice_role(str(line.get("role") or ""))
            if not role:
                continue
            text = str(line.get("text") or "").strip()
            if not text:
                continue
            ts_ms = _floor_sec_ms(parse_ts_ms(line.get("time"))) or fallback_ts
            out.append((role, text, ts_ms, "voice"))
    return out


def extract_codex_realtime_delegation(raw: str, ts_ms: Optional[int]) -> List[Tuple[str, str, Optional[int], str]]:
    """Split Codex `<realtime_delegation>` voice transcripts into clean human vs assistant lines."""
    out: List[Tuple[str, str, Optional[int], str]] = []
    delta = unwrap_tag(raw, "transcript_delta")
    last_user: Optional[str] = None
    if delta:
        for line in delta.splitlines():
            lt = line.strip()
            if not lt or ":" not in lt:
                continue
            speaker, utt_raw = lt.split(":", 1)
            role = _parse_voice_role(speaker)
            if not role:
                continue
            utt = utt_raw.strip()
            if not utt:
                continue
            if role == "user":
                if utt == last_user:
                    continue
                last_user = utt
            out.append((role, utt, ts_ms, "voice"))
    if not any(r == "user" for r, _, _, _ in out):
        inp = unwrap_tag(raw, "input")
        if inp and not inp.lower().startswith("the user just ended their realtime session"):
            out.insert(0, ("user", inp, ts_ms, "voice"))
    return out


def pair_messages_to_turns(
    session_id: str,
    host: str,
    msgs: Sequence[Tuple[Any, ...]],
    prompts_only: bool = False,
) -> List[Dict[str, Any]]:
    """Pair sequential `(role, text, ts_ms[, modality[, model]])` messages into Stet `NormalizedTurn` JSON dicts.

    When `prompts_only=True`, buffers the latest cleaned assistant reply (up to `MAX_ASST_CHARS`)
    and attaches it to the preceding turn (or emits a standalone response turn without advancing
    `t_idx`) whenever a subsequent user message arrives OR at end-of-session (trailing reply),
    delegating stance classification, dialogue/trailing-context gating, and proposal compaction
    strictly to Rust `stet ingest --prompts-only`.
    """
    turns: List[Dict[str, Any]] = []
    pending_prompt: Optional[Tuple[str, Optional[int], Optional[str]]] = None
    pending_assistant: Optional[Tuple[str, Optional[int], Optional[str], Optional[str]]] = None
    t_idx = 0

    def _build_turn(
        prompt: Optional[str],
        response: Optional[str],
        ts: Optional[int],
        modality: Optional[str],
        response_ts: Optional[int] = None,
        model: Optional[str] = None,
    ) -> Dict[str, Any]:
        rec: Dict[str, Any] = {
            "session_id": session_id,
            "turn_index": t_idx,
            "timestamp": ts,
            "host": host,
        }
        if prompt is not None:
            rec["prompt"] = prompt
        if response is not None:
            rec["response"] = response
            if response_ts is not None:
                rec["response_timestamp_ms"] = response_ts
            if model:
                rec["model"] = model
        if modality:
            rec["modality"] = modality
        return rec

    for item in msgs:
        role = item[0]
        raw_txt = item[1]
        ts_ms = item[2]
        modality = item[3] if len(item) >= 4 else None
        model = item[4] if len(item) >= 5 else None
        if isinstance(model, str):
            model = model.strip() or None
        else:
            model = None
        if role == "user":
            u = clean_user_text(raw_txt)
            if not u:
                continue
            attached_asst: Optional[Tuple[str, Optional[int], Optional[str], Optional[str]]] = None
            if (
                prompts_only
                and pending_assistant is not None
                and (pending_assistant[2] or None) == (modality or None)
            ):
                attached_asst = pending_assistant
            pending_assistant = None

            if attached_asst is not None:
                asst_text, asst_ts, asst_mod, asst_model = attached_asst
                if pending_prompt is not None and (pending_prompt[2] or None) == (asst_mod or None):
                    turns.append(
                        _build_turn(
                            pending_prompt[0],
                            asst_text,
                            pending_prompt[1],
                            pending_prompt[2],
                            asst_ts,
                            asst_model,
                        )
                    )
                    t_idx += 1
                    pending_prompt = None
                else:
                    if pending_prompt is not None:
                        turns.append(
                            _build_turn(
                                pending_prompt[0],
                                None,
                                pending_prompt[1],
                                pending_prompt[2],
                            )
                        )
                        t_idx += 1
                        pending_prompt = None
                    # Emit standalone assistant response turn right before the following user turn.
                    # Do NOT increment `t_idx` so human prompts keep strictly invariant `0, 1, 2, ...` indices.
                    turns.append(
                        _build_turn(
                            None,
                            asst_text,
                            asst_ts,
                            asst_mod,
                            asst_ts,
                            asst_model,
                        )
                    )
            elif pending_prompt is not None:
                turns.append(_build_turn(pending_prompt[0], None, pending_prompt[1], pending_prompt[2]))
                t_idx += 1
            pending_prompt = (u, ts_ms, modality)
        elif role == "assistant":
            if prompts_only:
                raw_stripped = (raw_txt or "").strip()
                if not raw_stripped or any(raw_stripped.startswith(p) for p in SYSTEM_PREFIXES):
                    continue
                a = clean_assistant_text(raw_stripped)
                if a:
                    pending_assistant = (a, ts_ms, modality, model)
            else:
                a = clean_assistant_text(raw_txt)
                if not a:
                    continue
                if pending_prompt is not None:
                    turns.append(
                        _build_turn(
                            pending_prompt[0],
                            a,
                            pending_prompt[1] or ts_ms,
                            pending_prompt[2] or modality,
                            ts_ms,
                            model,
                        )
                    )
                    pending_prompt = None
                    t_idx += 1
                else:
                    # Attach standalone assistant final message only if consecutive assistant messages are merged
                    if turns and turns[-1].get("session_id") == session_id and "response" in turns[-1]:
                        merged = turns[-1]["response"] + "\n\n" + a
                        turns[-1]["response"] = clean_assistant_text(merged) or turns[-1]["response"]
                        if ts_ms is not None:
                            turns[-1]["response_timestamp_ms"] = ts_ms
                        if model and not turns[-1].get("model"):
                            turns[-1]["model"] = model

    if prompts_only and pending_assistant is not None:
        asst_text, asst_ts, asst_mod, asst_model = pending_assistant
        if pending_prompt is not None and (pending_prompt[2] or None) == (asst_mod or None):
            turns.append(
                _build_turn(
                    pending_prompt[0],
                    asst_text,
                    pending_prompt[1],
                    pending_prompt[2],
                    asst_ts,
                    asst_model,
                )
            )
            pending_prompt = None
        else:
            if pending_prompt is not None:
                turns.append(_build_turn(pending_prompt[0], None, pending_prompt[1], pending_prompt[2]))
                t_idx += 1
                pending_prompt = None
            turns.append(_build_turn(None, asst_text, asst_ts, asst_mod, asst_ts, asst_model))
    elif pending_prompt is not None:
        turns.append(_build_turn(pending_prompt[0], None, pending_prompt[1], pending_prompt[2]))
    return turns


def file_sig(path: Path) -> str:
    st = path.stat()
    return f"{int(st.st_mtime)}:{st.st_size}"


# ---- 1. Antigravity (`agy`) ----------------------------------------------------------------


def stet_supports_voice_ingest() -> bool:
    """Return True iff the installed `STET_BIN` includes native Antigravity voice ingestion."""
    try:
        data = STET_BIN.read_bytes()
        return b"voice_transcript" in data and b"voice_call_context" in data
    except Exception:
        return False


def scan_agy_changes(state: Dict[str, Any]) -> Tuple[int, Dict[str, str]]:
    """Fast stat-only change check across Antigravity transcripts and voice chats for native Rust ingest."""
    root = Path(os.path.expanduser("~/.gemini/antigravity/brain"))
    voice_root = Path(os.path.expanduser("~/.gemini/antigravity/voice_chats"))
    seen: Dict[str, str] = dict(state.get("agy_files", {}))
    updated_seen = dict(seen)
    voice_bin_ready = stet_supports_voice_ingest()
    changed = 0

    if voice_root.is_dir():
        for vf in sorted(voice_root.glob("*.json")):
            if not vf.is_file():
                continue
            key = str(vf)
            sig = file_sig(vf)
            if seen.get(key) != sig:
                changed += 1
                if voice_bin_ready:
                    updated_seen[key] = sig

    if root.is_dir():
        for tr in sorted(root.glob("*/.system_generated/logs/transcript.jsonl")):
            key = str(tr)
            sig = file_sig(tr)
            if seen.get(key) != sig:
                changed += 1
                if voice_bin_ready:
                    updated_seen[key] = sig

    return changed, updated_seen


def harvest_agy(state: Dict[str, Any], prompts_only: bool) -> Tuple[List[Dict[str, Any]], Dict[str, str]]:
    root = Path(os.path.expanduser("~/.gemini/antigravity/brain"))
    voice_root = Path(os.path.expanduser("~/.gemini/antigravity/voice_chats"))
    seen: Dict[str, str] = dict(state.get("agy_files", {}))
    updated_seen = dict(seen)
    turns: List[Dict[str, Any]] = []
    voice_bin_ready = stet_supports_voice_ingest()

    voice_conv_ids: set[str] = set()
    if voice_root.is_dir():
        for vf in sorted(voice_root.glob("*.json")):
            if not vf.is_file():
                continue
            conv_id = vf.stem
            voice_conv_ids.add(conv_id)
            key = str(vf)
            sig = file_sig(vf)
            if seen.get(key) == sig:
                continue
            vmsgs = extract_agy_voice_chat_file(vf)
            if vmsgs:
                turns.extend(pair_messages_to_turns(conv_id, "antigravity", vmsgs, prompts_only))
            if voice_bin_ready:
                updated_seen[key] = sig

    if root.is_dir():
        for tr in sorted(root.glob("*/.system_generated/logs/transcript.jsonl")):
            key = str(tr)
            sig = file_sig(tr)
            if seen.get(key) == sig:
                continue
            conv_id = tr.parents[2].name
            include_inline_voice = conv_id not in voice_conv_ids
            has_inline_voice = False
            msgs: List[Tuple[Any, ...]] = []
            with open(tr, encoding="utf-8", errors="ignore") as f:
                for line in f:
                    if not line.strip():
                        continue
                    try:
                        d = json.loads(line)
                    except Exception:
                        continue
                    etype = d.get("type")
                    ts = parse_ts_ms(d.get("created_at"))
                    if etype == "USER_INPUT" and d.get("source") in (None, "USER_EXPLICIT", "USER"):
                        msgs.append(("user", str(d.get("content") or ""), ts))
                    elif etype == "PLANNER_RESPONSE":
                        c = str(d.get("content") or "").strip()
                        if c:
                            msgs.append(("assistant", c, ts, None, d.get("model")))
                    elif include_inline_voice and etype == "SYSTEM_MESSAGE" and d.get("source") in (None, "SYSTEM"):
                        vmsgs = extract_agy_voice_call_context(str(d.get("content") or ""))
                        if vmsgs:
                            has_inline_voice = True
                            msgs.extend(vmsgs)
            turns.extend(pair_messages_to_turns(conv_id, "antigravity", msgs, prompts_only))
            if voice_bin_ready or not has_inline_voice:
                updated_seen[key] = sig
    return turns, updated_seen


# ---- 2. Hermes (`~/.hermes/state.db`) ------------------------------------------------------


def scan_hermes_changes(state: Dict[str, Any]) -> Tuple[bool, int, str]:
    """Fast mtime/WAL + PK-tail check for Hermes `state.db` without parsing message rows in Python."""
    db_path = Path(os.path.expanduser("~/.hermes/state.db"))
    last_id = int(state.get("hermes_last_msg_id", 0))
    if not db_path.is_file():
        return False, last_id, ""

    wal_path = Path(f"{db_path}-wal")
    db_sig = f"{file_sig(db_path)}|{file_sig(wal_path) if wal_path.is_file() else ''}"
    if state.get("hermes_db_sig") == db_sig and last_id > 0:
        return False, last_id, db_sig

    con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5.0)
    try:
        row = con.execute(
            "SELECT id FROM messages WHERE role IN ('user', 'assistant') ORDER BY id DESC LIMIT 1"
        ).fetchone()
        max_id = int(row[0]) if row and row[0] is not None else 0
        return max_id > last_id, max(max_id, last_id), db_sig
    finally:
        con.close()


def harvest_hermes(state: Dict[str, Any], prompts_only: bool) -> Tuple[List[Dict[str, Any]], int]:
    db_path = Path(os.path.expanduser("~/.hermes/state.db"))
    last_id = int(state.get("hermes_last_msg_id", 0))
    turns: List[Dict[str, Any]] = []
    if not db_path.is_file():
        return turns, last_id

    con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5.0)
    try:
        cur = con.cursor()
        max_id = last_id
        by_sess: Dict[str, List[Tuple[str, str, Optional[int]]]] = {}
        for mid, sid, role, content, tool_calls, ts in cur.execute(
            "SELECT id, session_id, role, content, tool_calls, timestamp FROM messages "
            "WHERE id > ? AND role IN ('user', 'assistant') ORDER BY id ASC",
            (last_id,),
        ):
            if mid > max_id:
                max_id = int(mid)
            if not content or not str(content).strip():
                continue
            if role == "assistant" and tool_calls and str(tool_calls).strip() not in ("", "[]", "null"):
                # Keep substantive text replies even if tool_calls existed only when len >= 120; skip short chatter
                if len(str(content).strip()) < 120:
                    continue
            by_sess.setdefault(str(sid), []).append((str(role), str(content), parse_ts_ms(ts)))
        for sid, msgs in by_sess.items():
            turns.extend(pair_messages_to_turns(sid, "hermes", msgs, prompts_only))
        return turns, max_id
    finally:
        con.close()


# ---- 3. Z.ai (`ZCode` — `~/.zcode/cli/db/db.sqlite`) --------------------------------------


def harvest_zcode(state: Dict[str, Any], prompts_only: bool) -> Tuple[List[Dict[str, Any]], int]:
    db_path = Path(os.path.expanduser("~/.zcode/cli/db/db.sqlite"))
    last_ts = int(state.get("zcode_last_msg_ts", 0))
    turns: List[Dict[str, Any]] = []
    if not db_path.is_file():
        return turns, last_ts

    con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5.0)
    try:
        cur = con.cursor()
        # Fetch only top-level sessions (`parent_id IS NULL`) to skip subagent spam
        top_sessions = {r[0] for r in cur.execute("SELECT id FROM session WHERE parent_id IS NULL")}
        rows = list(
            cur.execute(
                "SELECT m.id, m.session_id, m.time_created, m.data FROM message m "
                "WHERE m.time_created > ? ORDER BY m.time_created ASC, m.sequence ASC",
                (last_ts,),
            )
        )
        if not rows:
            return turns, last_ts

        max_ts = last_ts
        cand_msgs: List[Tuple[str, str, int, str, Optional[str]]] = []
        msg_ids: List[str] = []
        for mid, sid, t_cr, mdata in rows:
            if t_cr and int(t_cr) > max_ts:
                max_ts = int(t_cr)
            if sid not in top_sessions:
                continue
            try:
                md = json.loads(mdata) if isinstance(mdata, str) else {}
            except Exception:
                continue
            role = md.get("role")
            if role not in ("user", "assistant"):
                continue
            model_id = (
                md.get("modelId")
                or md.get("modelID")
                or md.get("model")
                or None
            )
            if isinstance(model_id, str):
                model_id = model_id.strip() or None
            else:
                model_id = None
            cand_msgs.append((str(mid), str(sid), int(t_cr or 0), str(role), model_id))
            msg_ids.append(str(mid))

        # Batch fetch text parts for candidate messages
        parts_by_msg: Dict[str, List[str]] = {}
        for i in range(0, len(msg_ids), 400):
            chunk = msg_ids[i : i + 400]
            placeholders = ",".join("?" for _ in chunk)
            for p_mid, p_data in cur.execute(
                f"SELECT message_id, data FROM part WHERE message_id IN ({placeholders}) ORDER BY sequence ASC",
                chunk,
            ):
                try:
                    pd = json.loads(p_data) if isinstance(p_data, str) else {}
                except Exception:
                    continue
                if pd.get("type") == "text":
                    t = str(pd.get("text") or "").strip()
                    if t:
                        parts_by_msg.setdefault(str(p_mid), []).append(t)

        by_sess: Dict[str, List[Tuple[Any, ...]]] = {}
        for mid, sid, t_cr, role, model_id in cand_msgs:
            txt = "\n".join(parts_by_msg.get(mid, [])).strip()
            if txt:
                by_sess.setdefault(sid, []).append((role, txt, parse_ts_ms(t_cr), None, model_id if role == "assistant" else None))
        for sid, msgs in by_sess.items():
            turns.extend(pair_messages_to_turns(sid, "z.ai", msgs, prompts_only))
        return turns, max_ts
    finally:
        con.close()


# ---- 4. Grok (`~/.grok/sessions/**/chat_history.jsonl`) ------------------------------------


def harvest_grok(state: Dict[str, Any], prompts_only: bool) -> Tuple[List[Dict[str, Any]], Dict[str, str]]:
    root = Path(os.path.expanduser("~/.grok/sessions"))
    seen: Dict[str, str] = dict(state.get("grok_files", {}))
    updated_seen = dict(seen)
    turns: List[Dict[str, Any]] = []
    if not root.is_dir():
        return turns, updated_seen

    for gf in sorted(root.rglob("chat_history.jsonl")):
        key = str(gf)
        sig = file_sig(gf)
        if seen.get(key) == sig:
            continue
        sess_id = gf.parent.name
        mtime_ms = int(gf.stat().st_mtime * 1000)
        msgs: List[Tuple[str, str, Optional[int]]] = []
        with open(gf, encoding="utf-8", errors="ignore") as f:
            for line in f:
                if not line.strip():
                    continue
                try:
                    d = json.loads(line)
                except Exception:
                    continue
                t = d.get("type")
                ts = parse_ts_ms(d.get("timestamp")) or mtime_ms
                if t == "user":
                    txt = extract_text_from_blocks(d.get("content"))
                    if "<user_query>" in txt:
                        msgs.append(("user", txt, ts))
                elif t == "assistant":
                    txt = extract_text_from_blocks(d.get("content"))
                    if txt.strip():
                        grok_model = d.get("model_id") or d.get("model")
                        msgs.append(("assistant", txt, ts, None, grok_model))
        turns.extend(pair_messages_to_turns(sess_id, "grok", msgs, prompts_only))
        updated_seen[key] = sig
    return turns, updated_seen


# ---- 5. Claude Code (`~/.claude/projects/**/*.jsonl`) --------------------------------------


def harvest_claude(state: Dict[str, Any], prompts_only: bool) -> Tuple[List[Dict[str, Any]], Dict[str, str]]:
    root = Path(os.path.expanduser("~/.claude/projects"))
    seen: Dict[str, str] = dict(state.get("claude_files", {}))
    updated_seen = dict(seen)
    turns: List[Dict[str, Any]] = []
    if not root.is_dir():
        return turns, updated_seen

    for cf in sorted(root.rglob("*.jsonl")):
        if "/subagents/" in str(cf):
            continue
        key = str(cf)
        sig = file_sig(cf)
        if seen.get(key) == sig:
            continue
        sess_id = cf.stem
        msgs: List[Tuple[str, str, Optional[int]]] = []
        with open(cf, encoding="utf-8", errors="ignore") as f:
            for line in f:
                if not line.strip():
                    continue
                try:
                    d = json.loads(line)
                except Exception:
                    continue
                if d.get("isSidechain"):
                    continue
                t = d.get("type")
                if t not in ("user", "assistant"):
                    continue
                msg = d.get("message")
                if not isinstance(msg, dict):
                    continue
                txt = extract_text_from_blocks(msg.get("content"))
                if txt.strip():
                    claude_model = msg.get("model") if t == "assistant" else None
                    msgs.append((str(t), txt, parse_ts_ms(d.get("timestamp")), None, claude_model))
        turns.extend(pair_messages_to_turns(sess_id, "claude", msgs, prompts_only))
        updated_seen[key] = sig
    return turns, updated_seen


# ---- 6. Codex (`~/.codex/sessions/**/*.jsonl`) ---------------------------------------------


def harvest_codex(state: Dict[str, Any], prompts_only: bool) -> Tuple[List[Dict[str, Any]], Dict[str, str]]:
    root = Path(os.path.expanduser("~/.codex/sessions"))
    seen: Dict[str, str] = dict(state.get("codex_files", {}))
    updated_seen = dict(seen)
    turns: List[Dict[str, Any]] = []
    if not root.is_dir():
        return turns, updated_seen

    for cf in sorted(root.rglob("*.jsonl")):
        key = str(cf)
        sig = file_sig(cf)
        if seen.get(key) == sig:
            continue
        sess_id = cf.stem
        msgs: List[Tuple[Any, ...]] = []
        is_subagent = False
        current_model: Optional[str] = None
        with open(cf, encoding="utf-8", errors="ignore") as f:
            for line in f:
                if not line.strip():
                    continue
                try:
                    d = json.loads(line)
                except Exception:
                    continue
                t = d.get("type")
                p = d.get("payload")
                if not isinstance(p, dict):
                    continue
                if t == "session_meta":
                    src = p.get("source")
                    if (
                        isinstance(src, dict)
                        or src in ("subagent", "exec", "mcp")
                        or p.get("parent_session_id")
                    ):
                        is_subagent = True
                        break
                    if p.get("id"):
                        sess_id = str(p["id"])
                    if p.get("model"):
                        current_model = str(p["model"]).strip() or current_model
                    continue
                if t == "turn_context":
                    if p.get("model"):
                        current_model = str(p["model"]).strip() or current_model
                    continue
                if t == "response_item" and p.get("type") == "message":
                    role = p.get("role")
                    if role not in ("user", "assistant"):
                        continue
                    txt = extract_text_from_blocks(p.get("content"))
                    ts = parse_ts_ms(d.get("timestamp"))
                    if role == "user" and txt.lstrip().startswith("<realtime_delegation>"):
                        msgs.extend(extract_codex_realtime_delegation(txt, ts))
                    elif txt.strip():
                        msgs.append((str(role), txt, ts, None, current_model if role == "assistant" else None))
        if not is_subagent:
            turns.extend(pair_messages_to_turns(sess_id, "codex", msgs, prompts_only))
        updated_seen[key] = sig
    return turns, updated_seen


# ---- 7. Cursor (`~/Library/Application Support/Cursor/.../state.vscdb`) --------------------


def harvest_cursor(state: Dict[str, Any], prompts_only: bool) -> Tuple[List[Dict[str, Any]], Dict[str, int]]:
    db_path = Path(os.path.expanduser("~/Library/Application Support/Cursor/User/globalStorage/state.vscdb"))
    seen_composers: Dict[str, int] = dict(state.get("cursor_composers", {}))
    updated_seen = dict(seen_composers)
    turns: List[Dict[str, Any]] = []
    if not db_path.is_file():
        return turns, updated_seen

    con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5.0)
    try:
        cur = con.cursor()
        # Only non-subagent composers whose `lastUpdatedAt` changed
        changed_cids: List[Tuple[str, int]] = []
        for cid, upd, is_sub in cur.execute(
            "SELECT composerId, lastUpdatedAt, COALESCE(isSubagent, 0) FROM composerHeaders"
        ):
            if int(is_sub or 0) != 0:
                continue
            upd_i = int(upd or 0)
            if seen_composers.get(str(cid)) == upd_i:
                continue
            changed_cids.append((str(cid), upd_i))

        if not changed_cids:
            return turns, updated_seen
        changed_map = dict(changed_cids)
        bubbles_by_cid: Dict[str, List[Tuple[int, str, str, Optional[str]]]] = {}

        # Single indexed B-tree range scan (ASCII ':' = 58, ';' = 59) instead of N full table scans!
        for k, val in cur.execute(
            "SELECT key, value FROM cursorDiskKV WHERE key >= 'bubbleId:' AND key < 'bubbleId;'"
        ):
            if not val:
                continue
            parts = str(k).split(":", 2)
            if len(parts) < 3:
                continue
            cid = parts[1]
            if cid not in changed_map:
                continue
            try:
                d = json.loads(val)
            except Exception:
                continue
            txt = (d.get("text") or "").strip()
            if not txt:
                continue
            btype = d.get("type")
            role = "user" if btype == 1 else ("assistant" if btype == 2 else None)
            if not role:
                continue
            ts = parse_ts_ms(d.get("createdAt")) or changed_map[cid] or 0
            cursor_model: Optional[str] = None
            if role == "assistant":
                mi = d.get("modelInfo")
                if isinstance(mi, dict):
                    cursor_model = mi.get("modelName") or mi.get("model") or None
                if not cursor_model and isinstance(d.get("model"), str):
                    cursor_model = d.get("model")
            bubbles_by_cid.setdefault(cid, []).append((ts, role, txt, cursor_model))

        for cid, upd_i in changed_cids:
            bubbles = bubbles_by_cid.get(cid, [])
            bubbles.sort(key=lambda x: x[0])
            msgs = [(role, txt, ts if ts > 0 else None, None, mdl) for ts, role, txt, mdl in bubbles]
            turns.extend(pair_messages_to_turns(cid, "cursor", msgs, prompts_only))
            updated_seen[cid] = upd_i
        return turns, updated_seen
    finally:
        con.close()


# ---- 8. Obsidian ($STET_OBSIDIAN_DIR/**/*.md) ----------------------------------------------


def _is_excluded_ml_artifact_md(rel_path: Path) -> bool:
    """Strictly keep ML training logs, eval logs, and preregistration artifacts out of vault.db."""
    dir_parts = {p.lower() for p in rel_path.parts[:-1]}
    if dir_parts & {"training_logs", "train_logs", "preregistrations", "checkpoints", "eval_logs", "wandb"}:
        return True
    name = rel_path.name.lower()
    return any(
        tok in name
        for tok in (
            "preregistration",
            "prereg_",
            "prereg-",
            "training_log",
            "training-log",
            "train_log",
            "train-log",
            "eval_log",
            "eval-log",
        )
    )


def harvest_obsidian(
    state: Dict[str, Any],
    obsidian_dir: Optional[Path] = None,
) -> Tuple[List[Path], Dict[str, str]]:
    seen: Dict[str, str] = dict(state.get("obsidian_files", {}))
    updated_seen = dict(seen)
    changed: List[Path] = []
    root = obsidian_dir if obsidian_dir is not None else OBSIDIAN_DIR
    if root is None or not root.is_dir():
        return changed, updated_seen

    for md in sorted(root.rglob("*.md")):
        rel = md.relative_to(root)
        parts = set(rel.parts)
        if parts & {".obsidian", ".trash", ".git", "node_modules"}:
            continue
        if _is_excluded_ml_artifact_md(rel):
            continue
        key = str(md)
        sig = file_sig(md)
        if seen.get(key) == sig:
            continue
        changed.append(md)
        updated_seen[key] = sig
    return changed, updated_seen


# ---- Stet CLI Ingest Invoker ---------------------------------------------------------------


def stet_env() -> Dict[str, str]:
    env = os.environ.copy()
    env["STET_VAULT_KEY_FILE"] = str(VAULT_KEY)
    return env


def _run_stet_with_retry(
    cmd: List[str],
    input_text: Optional[str] = None,
    max_attempts: int = 6,
) -> subprocess.CompletedProcess[str]:
    """Run `stet` CLI with exponential backoff when SQLCipher WAL writer lock is temporarily busy."""
    last_proc: Optional[subprocess.CompletedProcess[str]] = None
    for attempt in range(max_attempts):
        proc = subprocess.run(cmd, input=input_text, text=True, capture_output=True, env=stet_env())
        last_proc = proc
        if proc.returncode == 0:
            return proc
        err_blob = (proc.stderr + " " + proc.stdout).lower()
        if "database is locked" in err_blob or "database is busy" in err_blob:
            time.sleep(0.5 * (2 ** attempt))
            continue
        return proc
    assert last_proc is not None
    return last_proc


def run_native_stet_source(source_name: str) -> Dict[str, int]:
    """Run native `stet ingest --source <antigravity|hermes> --prompts-only` for exact JCS parity."""
    cmd = [
        str(STET_BIN),
        "--vault",
        str(VAULT_DB),
        "--json",
        "ingest",
        "--source",
        source_name,
        "--prompts-only",
    ]
    proc = _run_stet_with_retry(cmd)
    if proc.returncode != 0:
        raise RuntimeError(f"native stet ingest --source {source_name} failed: {proc.stderr.strip() or proc.stdout.strip()}")
    try:
        rep = json.loads(proc.stdout)
        return {
            "ingested_nodes": int(rep.get("ingested_nodes", 0)),
            "ingested_arrows": int(rep.get("ingested_arrows", 0)),
            "skipped_duplicates": int(rep.get("skipped_duplicates", 0)),
            "filtered_noise": int(rep.get("filtered_noise", 0)),
        }
    except Exception:
        return {"ingested_nodes": 0, "ingested_arrows": 0, "skipped_duplicates": 0, "filtered_noise": 0}


def run_stet_ingest_turns(host: str, turns: List[Dict[str, Any]], prompts_only: bool) -> Dict[str, int]:
    totals = {"ingested_nodes": 0, "ingested_arrows": 0, "skipped_duplicates": 0, "filtered_noise": 0}
    i = 0
    while i < len(turns):
        end = min(i + BATCH_SIZE, len(turns))
        # Keep each session intact inside one atomic ingest batch whenever it fits within 2x BATCH_SIZE
        # so within-batch exact-ms dedup tracking and sequential `replies_to` chaining never split a session.
        while (
            end < len(turns)
            and (end - i) < BATCH_SIZE * 2
            and turns[end].get("session_id") == turns[end - 1].get("session_id")
        ):
            end += 1
        split_pair = (
            prompts_only
            and end < len(turns)
            and bool(turns[end - 1].get("response"))
            and turns[end].get("session_id") == turns[end - 1].get("session_id")
            and (turns[end].get("modality") or None) == (turns[end - 1].get("modality") or None)
        )
        chunk = turns[i:end]
        batch_start = i
        i = (end - 1) if (split_pair and (end - 1) > batch_start) else end
        payload = "\n".join(json.dumps(t, ensure_ascii=False) for t in chunk) + "\n"
        cmd = [
            str(STET_BIN),
            "--vault",
            str(VAULT_DB),
            "--json",
            "ingest",
            "--format",
            "turns",
            "--source-ref",
            host,
        ]
        if prompts_only:
            cmd.append("--prompts-only")
        cmd.append("-")
        proc = _run_stet_with_retry(cmd, input_text=payload)
        if proc.returncode != 0:
            raise RuntimeError(f"stet ingest ({host}, batch {batch_start}) failed: {proc.stderr.strip() or proc.stdout.strip()}")
        try:
            rep = json.loads(proc.stdout)
            totals["ingested_nodes"] += int(rep.get("ingested_nodes", 0))
            totals["ingested_arrows"] += int(rep.get("ingested_arrows", 0))
            totals["skipped_duplicates"] += int(rep.get("skipped_duplicates", 0))
            totals["filtered_noise"] += int(rep.get("filtered_noise", 0))
        except Exception:
            pass
        time.sleep(0.1)
    return totals


def run_stet_ingest_markdown(files: List[Path], obsidian_dir: Optional[Path] = None) -> Dict[str, int]:
    root = obsidian_dir if obsidian_dir is not None else OBSIDIAN_DIR
    totals = {"ingested_nodes": 0, "skipped_duplicates": 0, "files": 0, "errors": 0}
    for md in files:
        rel = str(md.relative_to(root)) if root is not None else md.name
        cmd = [
            str(STET_BIN),
            "--vault",
            str(VAULT_DB),
            "--json",
            "ingest",
            "--format",
            "markdown",
            "--source-ref",
            f"obsidian/{rel}",
            str(md),
        ]
        proc = _run_stet_with_retry(cmd)
        if proc.returncode != 0:
            totals["errors"] += 1
            continue
        totals["files"] += 1
        try:
            rep = json.loads(proc.stdout)
            totals["ingested_nodes"] += int(rep.get("ingested_nodes", 0))
            totals["skipped_duplicates"] += int(rep.get("skipped_duplicates", 0))
        except Exception:
            pass
    return totals


def load_state() -> Dict[str, Any]:
    if STATE_FILE.is_file():
        try:
            return json.loads(STATE_FILE.read_text(encoding="utf-8"))
        except Exception:
            return {}
    return {}


def save_state(state: Dict[str, Any]) -> None:
    STATE_FILE.parent.mkdir(parents=True, exist_ok=True)
    tmp = STATE_FILE.with_suffix(".tmp")
    tmp.write_text(json.dumps(state, indent=2), encoding="utf-8")
    tmp.replace(STATE_FILE)


def main() -> None:
    parser = argparse.ArgumentParser(description="Universal incremental Stet auto-ingest across all 8 local sources.")
    parser.add_argument("--dry-run", action="store_true", help="Count & preview turns/files without modifying vault or state.")
    parser.add_argument("--prompts-only", action="store_true", help="Ingest only human prompts (selectively capturing endorsed/rejected assistant proposals).")
    parser.add_argument(
        "--backfill-decisions",
        action="store_true",
        help="Re-scan transcript sources ignoring cached mtime/cursor watermarks in prompts-only selective-decision mode to backfill missing endorsed/rejected proposals and preference arrows.",
    )
    parser.add_argument("--embed", action="store_true", help="Run `stet compile --embed` via local Ollama.")
    parser.add_argument("--embed-limit", type=int, default=0, help="Max unembedded nodes per run (0 = all when new nodes exist; >0 = trickle-backfill up to N nodes every run).")
    parser.add_argument("--stances-limit", type=int, default=0, help="Run newest-first `stet compile --stances --limit N` after ingest inside the shared lock (0 = disabled).")
    parser.add_argument("--taste", action="store_true", help="Run policy-gated `stet compile --taste` (`reanalyze_taste`) after ingest/stances inside the shared lock.")
    parser.add_argument("--sources", default=",".join(ALL_SOURCES), help="Comma-separated subset of sources.")
    parser.add_argument("--obsidian-dir", type=Path, default=None, help="Path to an Obsidian vault directory (overrides STET_OBSIDIAN_DIR).")
    parser.add_argument("--include-exports", action="store_true", help="Also scan ~/Downloads & ~/.stet/inbox via optional local `ingest_exports` module.")
    parser.add_argument("--reset-state", action="store_true", help="Ignore sync_state.json watermarks (stet JCS still deduplicates).")
    parser.add_argument("--quiet", action="store_true", help="Minimal output (for background hooks/launchd).")
    args = parser.parse_args()

    lock_fh = None
    if not args.dry_run:
        LOCK_FILE.parent.mkdir(parents=True, exist_ok=True)
        lock_fh = open(LOCK_FILE, "w")
        try:
            fcntl.flock(lock_fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            if not args.quiet:
                print("[stet-sync] Another sync instance is already running; skipping.")
            return

    t0 = time.time()
    wanted = [s.strip().lower() for s in args.sources.split(",") if s.strip()]
    state = {} if args.reset_state else load_state()
    transcript_state = {} if (args.reset_state or args.backfill_decisions) else state
    effective_prompts_only = bool(args.prompts_only or args.backfill_decisions)
    new_state = dict(state)

    total_new_nodes = 0
    summary: Dict[str, Any] = {}

    harvesters = [
        ("agy", "agy_files", harvest_agy),
        ("hermes", "hermes_last_msg_id", harvest_hermes),
        ("zcode", "zcode_last_msg_ts", harvest_zcode),
        ("grok", "grok_files", harvest_grok),
        ("claude", "claude_files", harvest_claude),
        ("codex", "codex_files", harvest_codex),
        ("cursor", "cursor_composers", harvest_cursor),
    ]

    for name, state_key, fn in harvesters:
        if name not in wanted:
            continue
        t_s = time.time()
        if (not args.dry_run) and effective_prompts_only and name in ("agy", "hermes"):
            if name == "agy":
                changed_files, cursor = scan_agy_changes(transcript_state)
                should_run = changed_files > 0
                if should_run:
                    rep = run_native_stet_source("antigravity")
                    total_new_nodes += rep["ingested_nodes"]
                    summary[name] = {"changed_files": changed_files, **rep, "sec": round(time.time() - t_s, 2)}
                else:
                    summary[name] = {
                        "changed_files": 0,
                        "ingested_nodes": 0,
                        "ingested_arrows": 0,
                        "sec": round(time.time() - t_s, 2),
                    }
                new_state[state_key] = cursor
                save_state(new_state)
                if not args.quiet:
                    arrows_info = f" | new_arrows={summary[name].get('ingested_arrows', 0):4d}" if args.backfill_decisions else ""
                    print(
                        f"  [{name:8s}] native changed_files={changed_files:4d} | new_nodes={summary[name]['ingested_nodes']:5d}{arrows_info} ({summary[name]['sec']:.2f}s)",
                        flush=True,
                    )
            else:
                has_changes, max_id, db_sig = scan_hermes_changes(transcript_state)
                if has_changes:
                    rep = run_native_stet_source("hermes")
                    total_new_nodes += rep["ingested_nodes"]
                    summary[name] = {"max_msg_id": max_id, **rep, "sec": round(time.time() - t_s, 2)}
                else:
                    summary[name] = {
                        "max_msg_id": max_id,
                        "ingested_nodes": 0,
                        "ingested_arrows": 0,
                        "sec": round(time.time() - t_s, 2),
                    }
                new_state[state_key] = max_id
                if db_sig:
                    new_state["hermes_db_sig"] = db_sig
                save_state(new_state)
                if not args.quiet:
                    arrows_info = f" | new_arrows={summary[name].get('ingested_arrows', 0):4d}" if args.backfill_decisions else ""
                    print(
                        f"  [{name:8s}] native changed={int(has_changes):1d} (max_id={max_id}) | new_nodes={summary[name]['ingested_nodes']:5d}{arrows_info} ({summary[name]['sec']:.2f}s)",
                        flush=True,
                    )
            continue

        turns, cursor = fn(transcript_state, prompts_only=effective_prompts_only)
        n_with_resp = sum(1 for t in turns if t.get("response"))
        sample_p = turns[-1]["prompt"][:100].replace("\n", " ") if turns and turns[-1].get("prompt") else ""
        if args.dry_run:
            summary[name] = {
                "turns": len(turns),
                "with_response": n_with_resp,
                "scan_sec": round(time.time() - t_s, 2),
                "sample": sample_p,
            }
            if not args.quiet:
                print(f"  [{name:8s}] DRY-RUN turns={len(turns):5d} (with_asst={n_with_resp:5d}) in {time.time()-t_s:.2f}s | sample={sample_p!r}", flush=True)
        else:
            if turns:
                host_label = "z.ai" if name == "zcode" else ("antigravity" if name == "agy" else name)
                rep = run_stet_ingest_turns(host_label, turns, prompts_only=effective_prompts_only)
                total_new_nodes += rep["ingested_nodes"]
                summary[name] = {"turns": len(turns), **rep, "sec": round(time.time() - t_s, 2)}
            else:
                summary[name] = {"turns": 0, "ingested_nodes": 0, "ingested_arrows": 0, "sec": round(time.time() - t_s, 2)}
            new_state[state_key] = cursor
            # Persist watermark per source so an interrupted backfill resumes cleanly!
            save_state(new_state)
            if not args.quiet:
                arrows_info = f" | new_arrows={summary[name].get('ingested_arrows', 0):4d}" if args.backfill_decisions else ""
                print(f"  [{name:8s}] turns={summary[name]['turns']:5d} | new_nodes={summary[name]['ingested_nodes']:5d}{arrows_info} ({summary[name]['sec']:.2f}s)", flush=True)

    obsidian_dir = args.obsidian_dir.expanduser() if args.obsidian_dir is not None else OBSIDIAN_DIR
    if "obsidian" in wanted:
        t_s = time.time()
        md_files, md_cursor = harvest_obsidian(state, obsidian_dir=obsidian_dir)
        if args.dry_run:
            summary["obsidian"] = {"changed_md_files": len(md_files), "scan_sec": round(time.time() - t_s, 2)}
            if not args.quiet:
                print(f"  [obsidian] DRY-RUN changed_md_files={len(md_files):5d} in {time.time()-t_s:.2f}s", flush=True)
        else:
            if md_files:
                rep = run_stet_ingest_markdown(md_files, obsidian_dir=obsidian_dir)
                total_new_nodes += rep["ingested_nodes"]
                summary["obsidian"] = {**rep, "sec": round(time.time() - t_s, 2)}
            else:
                summary["obsidian"] = {"files": 0, "ingested_nodes": 0, "sec": round(time.time() - t_s, 2)}
            new_state["obsidian_files"] = md_cursor
            save_state(new_state)
            if not args.quiet:
                print(f"  [obsidian] files={summary['obsidian']['files']:5d} | new_nodes={summary['obsidian']['ingested_nodes']:5d} ({summary['obsidian']['sec']:.2f}s)", flush=True)

    if args.include_exports:
        try:
            import ingest_exports  # type: ignore
        except ModuleNotFoundError:
            if not args.quiet:
                print(
                    "  [exports ] skipped: optional external `ingest_exports` module is not installed on PYTHONPATH",
                    file=sys.stderr,
                    flush=True,
                )
        else:
            try:
                exp_new = ingest_exports.sync_exports(
                    new_state,
                    dry_run=args.dry_run,
                    prompts_only=effective_prompts_only,
                    reset_state=args.reset_state,
                    quiet=args.quiet,
                )
                total_new_nodes += exp_new
            except Exception as exc:
                if not args.quiet:
                    print(f"  [exports ] warning: {exc}", file=sys.stderr, flush=True)

    if (not args.dry_run) and args.embed and (total_new_nodes > 0 or args.embed_limit > 0):
        t_e = time.time()
        embed_cmd = [str(STET_BIN), "--vault", str(VAULT_DB), "compile", "--embed"]
        if args.embed_limit > 0:
            embed_cmd.extend(["--limit", str(args.embed_limit)])
        proc = _run_stet_with_retry(embed_cmd)
        if not args.quiet:
            print(f"  [embed   ] rc={proc.returncode} in {time.time()-t_e:.1f}s | {(proc.stdout or proc.stderr).strip()[:160]}", flush=True)

    if (not args.dry_run) and args.stances_limit > 0:
        t_st = time.time()
        stances_cmd = [
            str(STET_BIN),
            "--vault",
            str(VAULT_DB),
            "compile",
            "--stances",
            "--limit",
            str(args.stances_limit),
        ]
        proc = _run_stet_with_retry(stances_cmd)
        if not args.quiet:
            print(f"  [stances ] rc={proc.returncode} in {time.time()-t_st:.1f}s | {(proc.stdout or proc.stderr).strip()[:160]}", flush=True)

    if (not args.dry_run) and args.taste:
        t_ta = time.time()
        taste_cmd = [str(STET_BIN), "--vault", str(VAULT_DB), "compile", "--taste"]
        proc = _run_stet_with_retry(taste_cmd)
        if not args.quiet:
            print(f"  [taste   ] rc={proc.returncode} in {time.time()-t_ta:.1f}s | {(proc.stdout or proc.stderr).strip()[:160]}", flush=True)

    if not args.quiet:
        mode = "DRY-RUN" if args.dry_run else f"SYNC DONE (total_new_nodes={total_new_nodes})"
        print(f"[stet-sync] {mode} in {time.time()-t0:.2f}s", flush=True)


if __name__ == "__main__":
    main()
