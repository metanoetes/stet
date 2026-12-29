#!/usr/bin/env python3
"""Compile compact offline CJK lexicon (cjk-lexicon.json.gz) for Stet.

Combines:
  1. Curated classical overrides from the-big-learn (word-gloss-overrides.json +
     pinyin-overrides.json), plus high-frequency classical terms commonly
     surfaced by Stet's `wen` crawler.
  2. CC-CEDICT (125k+ entries) with smart sense ranking:
     - Common words (lowercase pinyin) beat proper nouns / surnames / places
       (so 无为 -> wú wéi "non-action", never Wuwei City).
     - Substantive definitions beat "variant of" / "see ..." / "surname ...".
     - Multi-sense glosses (up to 3 clean senses, classifiers stripped, <= 110 chars).
     - Full traditional -> simplified character map extracted from CC-CEDICT
       entries so both traditional and simplified input match cleanly.
  3. Per-character pinyin + English senses merged from the-big-learn's
     characters/index.json and CC-CEDICT 1-char entries.
"""
from __future__ import annotations

import argparse
import gzip
import json
import re
import urllib.request
from pathlib import Path

CEDICT_URL = "https://www.mdbg.net/chinese/export/cedict/cedict_1_0_ts_utf-8_mdbg.txt.gz"
CEDICT_LINE = re.compile(r"^(\S+)\s+(\S+)\s+\[(.*?)\]\s+/(.*)/$")
INLINE_CL_RE = re.compile(r"\s*\(CL:[^)]*\)")
MAX_WORD_LEN = 6
MAX_GLOSS_LEN = 110

_TONE_MARKS = {
    "a": "āáǎà", "e": "ēéěè", "i": "īíǐì", "o": "ōóǒò",
    "u": "ūúǔù", "ü": "ǖǘǚǜ", "A": "ĀÁǍÀ", "E": "ĒÉĚÈ",
    "I": "ĪÍǏÌ", "O": "ŌÓǑÒ", "U": "ŪÚǓÙ", "Ü": "ǕǗǙǛ",
}


def is_cjk_char(ch: str) -> bool:
    cp = ord(ch)
    return (
        0x3400 <= cp <= 0x4DBF
        or 0x4E00 <= cp <= 0x9FFF
        or 0xF900 <= cp <= 0xFAFF
        or 0x20000 <= cp <= 0x2FA1F
    )


def all_cjk(s: str) -> bool:
    return bool(s) and all(is_cjk_char(c) for c in s)


def _one_syllable(syll: str) -> str:
    s = syll.replace("u:", "ü").replace("U:", "Ü")
    m = re.match(r"^([a-züA-ZÜ]+?)([1-5])?$", s)
    if not m:
        return s
    base, tone = m.group(1), m.group(2)
    base = base.replace("v", "ü").replace("V", "Ü")
    if not tone or tone == "5":
        return base
    t = int(tone)
    vowels = "aeiouüAEIOUÜ"
    idx = -1
    for pri in ("a", "e", "o", "A", "E", "O"):
        if pri in base:
            idx = base.index(pri)
            break
    if idx < 0:
        v_pos = [i for i, c in enumerate(base) if c in vowels]
        if v_pos:
            seq = [v_pos[0]]
            for p in v_pos[1:]:
                if p == seq[-1] + 1:
                    seq.append(p)
                else:
                    break
            idx = seq[-1] if len(seq) >= 2 else seq[0]
    if idx < 0:
        return base
    c = base[idx]
    marked = _TONE_MARKS.get(c)
    if marked:
        return base[:idx] + marked[t - 1] + base[idx + 1 :]
    return base


def numeric_to_marked(numeric: str) -> str:
    return " ".join(_one_syllable(tok) for tok in numeric.strip().split())


def clean_defs(raw_defs: str) -> list[str]:
    out: list[str] = []
    for part in raw_defs.split("/"):
        d = INLINE_CL_RE.sub("", part).strip()
        if not d or d.startswith("CL:"):
            continue
        out.append(d)
    return out


def entry_priority(pinyin_num: str, defs: list[str]) -> tuple[int, int, int]:
    """Lower tuple = better primary entry for a headword."""
    first = defs[0].lower() if defs else ""
    is_proper = 1 if any(tok and tok[0].isupper() for tok in pinyin_num.split()) else 0
    is_surname = 1 if first.startswith("surname ") else 0
    is_ref = 1 if (
        first.startswith("see ")
        or first.startswith("variant of ")
        or first.startswith("old variant of ")
        or first.startswith("erhua variant of ")
        or first.startswith("archaic variant of ")
        or first.startswith("abbr. for ")
        or first.startswith("used in ")
    ) else 0
    is_taiwan_pr = 1 if first.startswith("taiwan pr.") or first.startswith("pr. ") else 0
    rank = is_surname * 8 + is_taiwan_pr * 6 + is_proper * 4 + is_ref * 2
    return (rank, 0 if defs else 1, len(first))


def format_gloss(defs: list[str], max_senses: int = 3, max_len: int = MAX_GLOSS_LEN) -> str:
    substantive = [
        d for d in defs
        if not d.lower().startswith("taiwan pr.")
        and not d.lower().startswith("pr. ")
        and not d.lower().startswith("also pr.")
    ]
    pool = substantive or defs
    chosen = pool[:max_senses]
    joined = "; ".join(chosen)
    if len(joined) > max_len:
        while len(chosen) > 1 and len("; ".join(chosen)) > max_len:
            chosen.pop()
        joined = "; ".join(chosen)
        if len(joined) > max_len:
            joined = joined[: max_len - 1].rstrip(" ;,") + "…"
    return joined


def load_tbl_overrides(tbl_char_dir: Path | None) -> tuple[dict[str, list[str]], dict[str, list[str]], dict[str, tuple[list[str], list[str]]]]:
    word_ov: dict[str, list[str]] = {}
    py_ov: dict[str, list[str]] = {}
    tbl_chars: dict[str, tuple[list[str], list[str]]] = {}

    if tbl_char_dir and tbl_char_dir.exists():
        wg_path = tbl_char_dir / "word-gloss-overrides.json"
        if wg_path.exists():
            d = json.loads(wg_path.read_text(encoding="utf-8"))
            for k, v in (d.get("entries") or {}).items():
                if k and isinstance(v, dict) and v.get("pinyin") and v.get("gloss"):
                    word_ov[k] = [v["pinyin"], v["gloss"], v.get("source", "classical")]

        py_path = tbl_char_dir / "pinyin-overrides.json"
        if py_path.exists():
            d = json.loads(py_path.read_text(encoding="utf-8"))
            for k, v in (d.get("entries") or {}).items():
                if k and isinstance(v, list) and len(v) == len(k):
                    py_ov[k] = v

        idx_path = tbl_char_dir / "index.json"
        if idx_path.exists():
            d = json.loads(idx_path.read_text(encoding="utf-8"))
            for e in d.get("entries") or []:
                c = e.get("character") or e.get("simplified")
                if not c or len(c) != 1:
                    continue
                pys = [p for p in (e.get("pinyin") or []) if isinstance(p, str) and p][:3]
                engs = [g for g in (e.get("english") or []) if isinstance(g, str) and g][:4]
                if pys or engs:
                    tbl_chars[c] = (pys, engs)

    # Curated classical core (verified senses)
    extra_classical = {
        "大学": ["dà xué", "The Great Learning (classical); university (modern)", "classical + modern"],
        "无为": ["wú wéi", "non-action; effortless action in accord with the Way (Daoism)", "classical"],
        "无为而治": ["wú wéi ér zhì", "to govern by non-action (effortless rule)", "classical"],
        "道可道": ["dào kě dào", "the Way that can be spoken of (Daodejing §1)", "classical"],
        "仁义": ["rén yì", "benevolence and righteousness (humaneness and rightness)", "classical"],
        "格物致知": ["gé wù zhì zhī", "to investigate things and extend knowledge to the utmost", "classical"],
        "知行合一": ["zhī xíng hé yī", "unity of knowledge and action (Wang Yangming)", "classical"],
        "天人合一": ["tiān rén hé yī", "unity of Heaven and humanity", "classical"],
        "慎独": ["shèn dú", "watchfulness when alone; self-vigilance in solitude", "classical"],
        "克己复礼": ["kè jǐ fù lǐ", "to subdue oneself and return to ritual propriety", "classical"],
        "齐物": ["qí wù", "equalizing things; leveling all perspectives (Zhuangzi)", "classical"],
        "逍遥": ["xiāo yáo", "free and unfettered wandering (Zhuangzi)", "classical"],
        "心性": ["xīn xìng", "mind-heart and innate nature", "classical"],
        "良知": ["liáng zhī", "innate moral knowing (Mencius / Wang Yangming)", "classical"],
    }
    for k, v in extra_classical.items():
        if k == "大学":
            word_ov[k] = v  # carry both classical and modern senses for general Stet usage
        else:
            word_ov.setdefault(k, v)

    return word_ov, py_ov, tbl_chars


def dedup_pinyin_case_insensitive(pys: list[str], limit: int = 3) -> list[str]:
    out: list[str] = []
    seen_lower: set[str] = set()
    for p in pys:
        key = p.lower()
        if key in seen_lower:
            continue
        seen_lower.add(key)
        out.append(p)
        if len(out) >= limit:
            break
    return out


def build(cedict_path: Path, tbl_char_dir: Path | None, out_gz: Path) -> None:
    if not cedict_path.exists():
        print(f"Downloading CC-CEDICT from {CEDICT_URL} ...")
        req = urllib.request.Request(CEDICT_URL, headers={"User-Agent": "stet-cjk-lexicon/1.0"})
        with urllib.request.urlopen(req, timeout=60) as r:
            raw = gzip.decompress(r.read())
        cedict_path.parent.mkdir(parents=True, exist_ok=True)
        cedict_path.write_bytes(raw)

    word_ov, py_ov, tbl_chars = load_tbl_overrides(tbl_char_dir)

    word_best: dict[str, tuple[tuple[int, int, int], str, str]] = {}
    char_candidates: dict[str, list[tuple[tuple[int, int, int], str, list[str]]]] = {}
    t2s_counts: dict[str, dict[str, int]] = {}

    text = cedict_path.read_text(encoding="utf-8", errors="replace")
    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        m = CEDICT_LINE.match(line)
        if not m:
            continue
        trad, simp, py_num, raw_defs = m.groups()
        defs = clean_defs(raw_defs)
        if not defs:
            continue

        if len(trad) == len(simp) and all_cjk(trad) and all_cjk(simp):
            for tc, sc in zip(trad, simp):
                if tc != sc:
                    bucket = t2s_counts.setdefault(tc, {})
                    bucket[sc] = bucket.get(sc, 0) + (5 if len(trad) == 1 else 1)

        if not all_cjk(simp):
            continue

        prio = entry_priority(py_num, defs)
        marked = numeric_to_marked(py_num)

        if len(simp) == 1:
            char_candidates.setdefault(simp, []).append((prio, marked, defs))
            if trad != simp and len(trad) == 1 and all_cjk(trad):
                char_candidates.setdefault(trad, []).append((prio, marked, defs))
        elif 2 <= len(simp) <= MAX_WORD_LEN:
            gloss = format_gloss(defs)
            if not gloss:
                continue
            prev = word_best.get(simp)
            if prev is None or prio < prev[0]:
                word_best[simp] = (prio, marked, gloss)

    t2s: dict[str, str] = {}
    for tc, counts in t2s_counts.items():
        best_sc = max(counts.items(), key=lambda kv: kv[1])[0]
        if best_sc != tc:
            t2s[tc] = best_sc

    words: dict[str, list[str]] = {
        k: [py, gl] for k, (_, py, gl) in sorted(word_best.items())
    }

    chars: dict[str, list] = {}
    all_char_keys = set(tbl_chars.keys()) | set(char_candidates.keys())
    for ch in sorted(all_char_keys):
        pys: list[str] = []
        engs: list[str] = []
        if ch in char_candidates:
            cands = sorted(char_candidates[ch], key=lambda x: x[0])
            for _, py, defs in cands:
                if py:
                    pys.append(py)
                for d in defs:
                    dl = d.lower()
                    if dl.startswith("taiwan pr.") or dl.startswith("pr. ") or dl.startswith("also pr."):
                        continue
                    if d not in engs and len(engs) < 4:
                        engs.append(d)
        if ch in tbl_chars:
            t_pys, t_engs = tbl_chars[ch]
            pys.extend(t_pys)
            for g in t_engs:
                if g not in engs and len(engs) < 4:
                    engs.append(g)
        pys = dedup_pinyin_case_insensitive(pys, limit=3)
        if pys or engs:
            chars[ch] = [pys, engs]

    payload = {
        "version": 1,
        "overrides": word_ov,
        "pinyinOverrides": py_ov,
        "t2s": t2s,
        "words": words,
        "chars": chars,
    }
    raw = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    gz = gzip.compress(raw, compresslevel=9)
    out_gz.parent.mkdir(parents=True, exist_ok=True)
    out_gz.write_bytes(gz)

    print(
        f"Built {out_gz}: "
        f"overrides={len(word_ov)}, pyOverrides={len(py_ov)}, "
        f"t2s={len(t2s)}, words={len(words)}, chars={len(chars)} | "
        f"raw={len(raw)/1024/1024:.2f}MB, gz={len(gz)/1024/1024:.2f}MB"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="Compile offline CJK lexicon for Stet.")
    parser.add_argument("--cedict", type=Path, default=Path("/tmp/stet_cedict_ts.u8"))
    parser.add_argument("--tbl-chars", type=Path, default=Path("/Users/peterwei/wokshop/the-big-learn/content/references/characters"))
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    build(args.cedict, args.tbl_chars, args.out)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
