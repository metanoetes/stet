// Offline CJK phrase segmentation, pinyin + tone sandhi, and 3-tier gloss lookup.
//
// 3-tier local provenance model (never mutating curated/CC-CEDICT tiers):
//   Tier 1: Personal user overrides (`~/.stet/cjk-overrides.json`) + curated classical overrides
//           (`cjk-lexicon.json.gz#overrides`, seeded from `the-big-learn`).
//   Tier 2: Offline CC-CEDICT compounds (`cjk-lexicon.json.gz#words`, 109k+ compounds) &
//           per-character dictionary (`chars`, 15.5k+ traditional & simplified chars), matched
//           across both simplified and traditional via `t2s`.
//   Tier 3: Offline LLM fallback cache (`~/.stet/cjk-llm-cache.json`, `0600`, atomic writes).
//           Consulted ONLY for gloss lookup (never phrase segmentation), always keeping honest
//           `source: "llm"` + `model` provenance until explicitly pinned to Tier 1 by the user.

import { randomBytes } from 'node:crypto'
import { chmodSync, existsSync, mkdirSync, readFileSync, renameSync, statSync, unlinkSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { gunzipSync } from 'node:zlib'

export const MAX_MATCH_LEN = 8

const HERE = dirname(fileURLToPath(import.meta.url))

/** True for a single CJK Unified Ideograph rune (common + Ext A + Compat + Ext B-F). */
export function isCjkRune(r) {
  if (!r) return false
  const cp = r.codePointAt(0)
  if (cp === undefined) return false
  return (
    (cp >= 0x3400 && cp <= 0x4dbf)
    || (cp >= 0x4e00 && cp <= 0x9fff)
    || (cp >= 0xf900 && cp <= 0xfaff)
    || (cp >= 0x20000 && cp <= 0x2fa1f)
  )
}

export function hasCjkText(text) {
  if (typeof text !== 'string' || text.length === 0) return false
  return /[\u3400-\u4DBF\u4E00-\u9FFF\uF900-\uFAFF]|\uD840[\uDC00-\uDFFF]|[\uD841-\uD868][\uDC00-\uDFFF]|\uD869[\uDC00-\uDEDF]/.test(text)
}

const TONE_MARKS = Object.freeze({
  ā: 1, ē: 1, ī: 1, ō: 1, ū: 1, ǖ: 1, Ā: 1, Ē: 1, Ī: 1, Ō: 1, Ū: 1, Ǖ: 1,
  á: 2, é: 2, í: 2, ó: 2, ú: 2, ǘ: 2, Á: 2, É: 2, Í: 2, Ó: 2, Ú: 2, Ǘ: 2,
  ǎ: 3, ě: 3, ǐ: 3, ǒ: 3, ǔ: 3, ǚ: 3, Ǎ: 3, Ě: 3, Ǐ: 3, Ǒ: 3, Ǔ: 3, Ǚ: 3,
  à: 4, è: 4, ì: 4, ò: 4, ù: 4, ǜ: 4, À: 4, È: 4, Ì: 4, Ò: 4, Ù: 4, Ǜ: 4,
})

const T3_TO_T2 = Object.freeze({
  ǎ: 'á', ě: 'é', ǐ: 'í', ǒ: 'ó', ǔ: 'ú', ǚ: 'ǘ',
  Ǎ: 'Á', Ě: 'É', Ǐ: 'Í', Ǒ: 'Ó', Ǔ: 'Ú', Ǚ: 'Ǘ',
})

const PLAIN_VOWELS = new Set(['a', 'e', 'i', 'o', 'u', 'ü', 'A', 'E', 'I', 'O', 'U', 'Ü'])

export function toneOfSyllable(syllable) {
  if (typeof syllable !== 'string' || !syllable) return null
  const num = syllable.match(/[1-5]/)
  if (num) {
    const d = Number(num[0])
    return d === 5 ? 0 : d
  }
  for (const ch of syllable) {
    if (TONE_MARKS[ch] !== undefined) return TONE_MARKS[ch]
  }
  for (const ch of syllable) {
    if (PLAIN_VOWELS.has(ch)) return 0
  }
  return null
}

function flipT3ToT2(syll) {
  let out = ''
  for (const ch of syll) {
    out += T3_TO_T2[ch] || ch
  }
  return out
}

/**
 * Tone sandhi post-pass matching `the-big-learn/tools/build_pinyin.py`:
 *   - 3rd tone before 3rd tone -> 2nd tone (left-to-right chained)
 *   - 不 (bù) before 4th tone -> bú (skipping non-CJK empty slots)
 */
export function applyToneSandhi(runes, syllables) {
  const out = syllables.slice()
  for (let i = 0; i < out.length - 1; i += 1) {
    if (out[i] && toneOfSyllable(out[i]) === 3 && out[i + 1] && toneOfSyllable(out[i + 1]) === 3) {
      out[i] = flipT3ToT2(out[i])
    }
  }
  for (let i = 0; i < out.length; i += 1) {
    if (out[i] === 'bù' && (runes[i] === '不' || !runes[i])) {
      let j = i + 1
      while (j < out.length && !out[j]) j += 1
      if (j < out.length && toneOfSyllable(out[j]) === 4) {
        out[i] = 'bú'
      }
    }
  }
  return out
}

/** Split a space-separated word pinyin string into exact per-char slots, or null on mismatch. */
export function splitPinyinSyllables(pinyin, count) {
  if (typeof pinyin !== 'string' || !pinyin.trim() || count <= 0) return null
  const parts = pinyin.trim().split(/\s+/).filter(Boolean)
  return parts.length === count ? parts : null
}

export function defaultLexiconPath() {
  const envPath = process.env.STET_CJK_LEXICON?.trim()
  if (envPath) return resolve(envPath)
  const candidates = [
    resolve(HERE, '../data/cjk-lexicon.json.gz'),
    resolve(HERE, './cjk-lexicon.json.gz'),
    join(homedir(), '.stet', 'cjk-lexicon.json.gz'),
  ]
  for (const c of candidates) {
    if (existsSync(c)) return c
  }
  return candidates[0]
}

export function defaultUserDataDir() {
  const envDir = process.env.STET_CJK_DATA_DIR?.trim()
  if (envDir) return resolve(envDir)
  return join(homedir(), '.stet')
}

function readJsonFileSafe(filePath, fallback) {
  try {
    if (!existsSync(filePath)) return { mtimeMs: 0, data: fallback }
    const st = statSync(filePath)
    const parsed = JSON.parse(readFileSync(filePath, 'utf8'))
    return {
      mtimeMs: st.mtimeMs,
      data: parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : fallback,
    }
  } catch {
    return { mtimeMs: 0, data: fallback }
  }
}

function writeJsonAtomic(filePath, payload) {
  const dir = dirname(filePath)
  mkdirSync(dir, { recursive: true, mode: 0o700 })
  const tmpPath = join(dir, `.${randomBytes(8).toString('hex')}.tmp`)
  const raw = JSON.stringify(payload, null, 2) + '\n'
  try {
    writeFileSync(tmpPath, raw, { encoding: 'utf8', mode: 0o600 })
    try { chmodSync(tmpPath, 0o600) } catch { /* ignore on non-POSIX */ }
    renameSync(tmpPath, filePath)
    try { chmodSync(filePath, 0o600) } catch { /* ignore on non-POSIX */ }
  } catch (err) {
    try { unlinkSync(tmpPath) } catch { /* ignore */ }
    throw err
  }
}

function loadRawLexicon(lexiconPath) {
  const empty = { version: 1, overrides: {}, pinyinOverrides: {}, t2s: {}, words: {}, chars: {} }
  if (!lexiconPath || !existsSync(lexiconPath)) return empty
  const buf = readFileSync(lexiconPath)
  const text = lexiconPath.endsWith('.gz') ? gunzipSync(buf).toString('utf8') : buf.toString('utf8')
  const parsed = JSON.parse(text)
  return {
    version: parsed.version ?? 1,
    overrides: parsed.overrides && typeof parsed.overrides === 'object' ? parsed.overrides : {},
    pinyinOverrides: parsed.pinyinOverrides && typeof parsed.pinyinOverrides === 'object' ? parsed.pinyinOverrides : {},
    t2s: parsed.t2s && typeof parsed.t2s === 'object' ? parsed.t2s : {},
    words: parsed.words && typeof parsed.words === 'object' ? parsed.words : {},
    chars: parsed.chars && typeof parsed.chars === 'object' ? parsed.chars : {},
  }
}

/**
 * Create a lazy-loaded, 3-tier CJK lexicon engine.
 *
 * Options:
 *   - `lexiconPath`: path to `cjk-lexicon.json.gz` (or plain `.json` for tests)
 *   - `lexiconData`: preloaded lexicon object (for fast unit tests with no disk I/O)
 *   - `userDataDir`: directory storing `cjk-overrides.json` (Tier 1) and `cjk-llm-cache.json` (Tier 3)
 */
export function createCjkLexicon({
  lexiconPath = null,
  lexiconData = null,
  userDataDir = null,
} = {}) {
  let base = lexiconData
  const resolvedLexiconPath = lexiconPath || (lexiconData ? null : defaultLexiconPath())
  const dataDir = userDataDir || defaultUserDataDir()
  const personalPath = join(dataDir, 'cjk-overrides.json')
  const llmCachePath = join(dataDir, 'cjk-llm-cache.json')

  let personalState = { mtimeMs: -1, entries: {} }
  let llmState = { mtimeMs: -1, entries: {} }

  function ensureBase() {
    if (!base) {
      base = loadRawLexicon(resolvedLexiconPath)
    }
    return base
  }

  function refreshPersonal() {
    try {
      if (!existsSync(personalPath)) {
        personalState = { mtimeMs: 0, entries: {} }
        return personalState.entries
      }
      const st = statSync(personalPath)
      if (st.mtimeMs !== personalState.mtimeMs) {
        const loaded = readJsonFileSafe(personalPath, { version: 1, entries: {} })
        const entries = loaded.data?.entries && typeof loaded.data.entries === 'object'
          ? loaded.data.entries
          : {}
        personalState = { mtimeMs: loaded.mtimeMs, entries }
      }
    } catch {
      personalState = { mtimeMs: 0, entries: {} }
    }
    return personalState.entries
  }

  function refreshLlmCache() {
    try {
      if (!existsSync(llmCachePath)) {
        llmState = { mtimeMs: 0, entries: {} }
        return llmState.entries
      }
      const st = statSync(llmCachePath)
      if (st.mtimeMs !== llmState.mtimeMs) {
        const loaded = readJsonFileSafe(llmCachePath, { version: 1, entries: {} })
        const entries = loaded.data?.entries && typeof loaded.data.entries === 'object'
          ? loaded.data.entries
          : {}
        llmState = { mtimeMs: loaded.mtimeMs, entries }
      }
    } catch {
      llmState = { mtimeMs: 0, entries: {} }
    }
    return llmState.entries
  }

  function toSimplified(text) {
    const t2s = ensureBase().t2s
    let out = ''
    for (const ch of text) {
      out += t2s[ch] || ch
    }
    return out
  }

  function lookupPersonal(phrase, simp) {
    const personal = refreshPersonal()
    return personal[phrase] || personal[simp] || null
  }

  function lookupLlmCache(phrase, simp) {
    const cache = refreshLlmCache()
    return cache[phrase] || cache[simp] || null
  }

  function lookupCharEntry(ch) {
    const lex = ensureBase()
    const direct = lex.chars[ch]
    if (direct) {
      return {
        pinyin: Array.isArray(direct[0]) ? direct[0] : [],
        english: Array.isArray(direct[1]) ? direct[1] : [],
      }
    }
    const simp = lex.t2s[ch]
    if (simp && lex.chars[simp]) {
      const fb = lex.chars[simp]
      return {
        pinyin: Array.isArray(fb[0]) ? fb[0] : [],
        english: Array.isArray(fb[1]) ? fb[1] : [],
      }
    }
    return { pinyin: [], english: [] }
  }

  /**
   * Look up a single word/phrase across Tiers 1 -> 2 -> 3 (used by both annotation and fallback).
   */
  function lookupWord(rawWord) {
    const word = String(rawWord || '').trim()
    if (!word) return null
    const lex = ensureBase()
    const simp = toSimplified(word)

    // Tier 1a: Personal override
    const pers = lookupPersonal(word, simp)
    if (pers && pers.gloss) {
      return {
        word,
        pinyin: pers.pinyin || null,
        gloss: pers.gloss,
        source: 'personal',
        detail: pers.source || 'personal override',
      }
    }

    // Tier 1b: Curated classical override
    const ov = lex.overrides[word] || lex.overrides[simp]
    if (ov) {
      return {
        word,
        pinyin: ov[0] || null,
        gloss: ov[1] || null,
        source: 'classical-override',
        detail: ov[2] || 'classical (curated)',
      }
    }

    // Tier 2: CC-CEDICT compound
    const cedict = lex.words[word] || lex.words[simp]
    if (cedict) {
      return {
        word,
        pinyin: cedict[0] || null,
        gloss: cedict[1] || null,
        source: 'CC-CEDICT',
        detail: 'CC-CEDICT',
      }
    }

    // Tier 3: Offline LLM cache (gloss-only; never drives segmentation)
    const llm = lookupLlmCache(word, simp)
    if (llm && llm.gloss) {
      return {
        word,
        pinyin: llm.pinyin || null,
        gloss: llm.gloss,
        source: 'llm',
        model: llm.model || null,
        detail: llm.model ? `AI · ${llm.model}` : 'AI',
      }
    }

    return null
  }

  /**
   * Annotate one text string into grouped `spans` and aligned `pinyinPerChar`.
   *
   * Segmentation uses ONLY Tiers 1 & 2 (personal overrides -> classical overrides -> CC-CEDICT ->
   * single-char fallback) so Tier 3 LLM entries never unpredictably alter word boundaries.
   * For any span that lacks a Tier 1/2 gloss (or single-char span), we still attach any cached
   * Tier 3 LLM gloss if one exists for that exact span word.
   */
  function annotateText(text, charCollector = null) {
    if (typeof text !== 'string' || !hasCjkText(text)) {
      return { spans: [], pinyinPerChar: [] }
    }
    const lex = ensureBase()
    const personal = refreshPersonal()
    const llmCache = refreshLlmCache()

    const runes = Array.from(text)
    const n = runes.length
    const spans = []
    const rawPinyin = new Array(n).fill('')

    // Pass 1: Deterministic longest-match segmentation using Tiers 1 & 2 ONLY.
    let i = 0
    while (i < n) {
      const r = runes[i]
      if (!isCjkRune(r)) {
        i += 1
        continue
      }

      let matched = false
      const maxLen = Math.min(n - i, MAX_MATCH_LEN)
      for (let len = maxLen; len >= 1; len -= 1) {
        // Stop extending across a non-CJK rune
        let allCjkRun = true
        for (let k = 0; k < len; k += 1) {
          if (!isCjkRune(runes[i + k])) {
            allCjkRun = false
            break
          }
        }
        if (!allCjkRun) continue

        const phrase = runes.slice(i, i + len).join('')
        const simp = toSimplified(phrase)

        // Tier 1a: Personal override
        const pers = personal[phrase] || personal[simp]
        if (pers && pers.gloss) {
          spans.push({
            start: i,
            end: i + len,
            word: phrase,
            pinyin: pers.pinyin || null,
            gloss: pers.gloss,
            source: 'personal',
          })
          i += len
          matched = true
          break
        }

        // Tier 1b: Curated classical override
        const ov = lex.overrides[phrase] || lex.overrides[simp]
        if (ov) {
          spans.push({
            start: i,
            end: i + len,
            word: phrase,
            pinyin: ov[0] || null,
            gloss: ov[1] || null,
            source: 'classical-override',
          })
          i += len
          matched = true
          break
        }

        // Tier 2: CC-CEDICT compound (2+ chars only, matching the-big-learn)
        if (len >= 2) {
          const entry = lex.words[phrase] || lex.words[simp]
          if (entry) {
            spans.push({
              start: i,
              end: i + len,
              word: phrase,
              pinyin: entry[0] || null,
              gloss: entry[1] || null,
              source: 'CC-CEDICT',
            })
            i += len
            matched = true
            break
          }
        }
      }

      if (!matched) {
        const simpR = toSimplified(r)
        const cached = llmCache[r] || llmCache[simpR]
        spans.push({
          start: i,
          end: i + 1,
          word: r,
          pinyin: cached?.pinyin || null,
          gloss: cached?.gloss || null,
          source: cached?.gloss ? 'llm' : 'char',
          ...(cached?.model ? { model: cached.model } : {}),
        })
        i += 1
      }
    }

    // Pass 2: Context-aware pinyin assignment.
    // 2a. Curated classical pinyin overrides (longest-match across the whole text)
    let p = 0
    while (p < n) {
      if (!isCjkRune(runes[p])) {
        p += 1
        continue
      }
      let hit = false
      const maxLen = Math.min(n - p, MAX_MATCH_LEN)
      for (let len = maxLen; len >= 2; len -= 1) {
        let allCjkRun = true
        for (let k = 0; k < len; k += 1) {
          if (!isCjkRune(runes[p + k])) {
            allCjkRun = false
            break
          }
        }
        if (!allCjkRun) continue
        const phrase = runes.slice(p, p + len).join('')
        const simp = toSimplified(phrase)
        const pyList = lex.pinyinOverrides[phrase] || lex.pinyinOverrides[simp]
        if (Array.isArray(pyList) && pyList.length === len) {
          for (let k = 0; k < len; k += 1) rawPinyin[p + k] = pyList[k]
          p += len
          hit = true
          break
        }
      }
      if (!hit) p += 1
    }

    // 2b. Fill remaining positions from matched word span pinyin (context-disambiguated!)
    for (const span of spans) {
      const len = span.end - span.start
      const parts = splitPinyinSyllables(span.pinyin, len)
      if (parts) {
        for (let k = 0; k < len; k += 1) {
          if (!rawPinyin[span.start + k]) {
            rawPinyin[span.start + k] = parts[k]
          }
        }
      }
    }

    // 2c. Per-character fallback for any remaining CJK rune
    for (let k = 0; k < n; k += 1) {
      if (!isCjkRune(runes[k])) continue
      const ch = runes[k]
      const info = lookupCharEntry(ch)
      if (charCollector && !charCollector[ch]) {
        charCollector[ch] = info
      }
      if (!rawPinyin[k] && info.pinyin.length > 0) {
        rawPinyin[k] = info.pinyin[0]
      }
    }

    // Pass 3: Tone sandhi
    const pinyinPerChar = applyToneSandhi(runes, rawPinyin)

    // Keep each multi-char span's displayed word pinyin aligned with sandhi/overrides when missing
    for (const span of spans) {
      const slice = pinyinPerChar.slice(span.start, span.end)
      if (slice.every(Boolean)) {
        span.charPinyin = slice
        if (!span.pinyin) {
          span.pinyin = slice.join(' ')
        }
      } else {
        span.charPinyin = slice
      }
    }

    return { spans, pinyinPerChar }
  }

  function annotateBatch(texts) {
    const chars = {}
    const results = texts.map((t) => annotateText(t, chars))
    return { results, chars }
  }

  function savePersonalOverride({ word, pinyin = '', gloss, source = 'personal' }) {
    const key = String(word || '').trim()
    const cleanGloss = String(gloss || '').trim().slice(0, 240)
    const cleanPinyin = String(pinyin || '').trim().slice(0, 120)
    if (!key || !cleanGloss) throw new Error('word and gloss are required')

    const existing = refreshPersonal()
    const next = {
      ...existing,
      [key]: {
        pinyin: cleanPinyin || null,
        gloss: cleanGloss,
        source,
        updated_at: Date.now(),
      },
    }
    writeJsonAtomic(personalPath, { version: 1, entries: next })
    personalState = { mtimeMs: statSync(personalPath).mtimeMs, entries: next }
    return next[key]
  }

  function clearPersonalOverride(word) {
    const key = String(word || '').trim()
    if (!key) return false
    const existing = refreshPersonal()
    const simp = toSimplified(key)
    if (!(key in existing) && !(simp in existing)) return false
    const next = { ...existing }
    delete next[key]
    delete next[simp]
    writeJsonAtomic(personalPath, { version: 1, entries: next })
    personalState = { mtimeMs: statSync(personalPath).mtimeMs, entries: next }
    return true
  }

  function saveLlmCacheEntry({ word, pinyin = '', gloss, model = null }) {
    const key = String(word || '').trim()
    const cleanGloss = String(gloss || '').trim().slice(0, 200)
    const cleanPinyin = String(pinyin || '').trim().slice(0, 120)
    if (!key || !cleanGloss) throw new Error('word and gloss are required')

    const existing = refreshLlmCache()
    const next = {
      ...existing,
      [key]: {
        word: key,
        pinyin: cleanPinyin || null,
        gloss: cleanGloss,
        model: model || null,
        source: 'llm',
        created_at: Date.now(),
      },
    }
    writeJsonAtomic(llmCachePath, { version: 1, entries: next })
    llmState = { mtimeMs: statSync(llmCachePath).mtimeMs, entries: next }
    return next[key]
  }

  function clearLlmCacheEntry(word) {
    const key = String(word || '').trim()
    if (!key) return false
    const existing = refreshLlmCache()
    const simp = toSimplified(key)
    if (!(key in existing) && !(simp in existing)) return false
    const next = { ...existing }
    delete next[key]
    delete next[simp]
    writeJsonAtomic(llmCachePath, { version: 1, entries: next })
    llmState = { mtimeMs: statSync(llmCachePath).mtimeMs, entries: next }
    return true
  }

  return {
    annotateText,
    annotateBatch,
    lookupWord,
    lookupCharEntry,
    toSimplified,
    savePersonalOverride,
    clearPersonalOverride,
    saveLlmCacheEntry,
    clearLlmCacheEntry,
    paths: { lexicon: resolvedLexiconPath, personal: personalPath, llmCache: llmCachePath },
  }
}
