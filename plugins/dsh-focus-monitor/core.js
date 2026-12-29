// Pure deterministic attention classification, reading-band scoring, deduplication,
// and epigenetic memome flag planning for `@stet/dsh-focus-monitor`.
//
// Zero DOM, network, filesystem, or wall-clock dependencies so every rule is
// deterministically testable and mirrors Stet's `crates/stet-vault/src/v8/memome.rs`
// `SetMemomeFlagRequest` contract.

export const SURFACES = Object.freeze(['idle', 'prompter', 'composer', 'reader', 'menu'])
export const TRIGGERS = Object.freeze(['highlight', 'dwell', 'edit'])
export const MODES = Object.freeze(['highlight_and_dwell', 'highlight_only', 'paused'])

export const DEFAULT_IDLE_TIMEOUT_MS = 30_000
export const DEFAULT_DWELL_MIN_MS = 3_000
export const DEFAULT_DEEP_DWELL_MS = 8_000
export const DEFAULT_HIGHLIGHT_DEBOUNCE_MS = 450
export const MIN_TEXT_CHARS = 12
export const MAX_QUERY_CHARS = 1_200

export const DEDUP_DWELL_WINDOW_MS = 5 * 60 * 1_000
export const DEDUP_HIGHLIGHT_WINDOW_MS = 90 * 1_000
export const DEDUP_EDIT_WINDOW_MS = 2 * 60 * 1_000
export const MIN_EMIT_GAP_DWELL_MS = 2_500
export const MIN_EMIT_GAP_HIGHLIGHT_MS = 750

export const DEFAULT_SEARCH_LIMIT = 5
export const DEFAULT_MIN_SCORE = 0.25

const ZERO_WIDTH_RE = /[\u200B-\u200D\uFEFF]/g
const MULTISPACE_RE = /\s+/g

export function isValidSurface(value) {
  return typeof value === 'string' && SURFACES.includes(value)
}

export function isValidTrigger(value) {
  return typeof value === 'string' && TRIGGERS.includes(value)
}

export function isValidMode(value) {
  return typeof value === 'string' && MODES.includes(value)
}

/**
 * Collapse whitespace, strip zero-width characters, and cap length cleanly at a
 * word boundary so Stet's FTS5/vector search gets dense semantic signal.
 */
export function normalizeAttentionText(raw, maxLen = MAX_QUERY_CHARS) {
  if (typeof raw !== 'string') return ''
  const cleaned = raw.replace(ZERO_WIDTH_RE, '').replace(MULTISPACE_RE, ' ').trim()
  if (cleaned.length <= maxLen) return cleaned
  const sliced = cleaned.slice(0, maxLen)
  const lastSpace = sliced.lastIndexOf(' ')
  return (lastSpace > Math.floor(maxLen * 0.65) ? sliced.slice(0, lastSpace) : sliced).trim()
}

/**
 * Deterministic 64-bit FNV-1a hex fingerprint (no Node crypto dependency so it runs
 * identically in both browser client and Node host).
 */
export function fingerprintText(surface, trigger, normalizedText) {
  const input = `${surface}\0${trigger}\0${normalizedText.toLowerCase()}`
  let h1 = 0x811c9dc5
  let h2 = 0x9e3779b1
  for (let i = 0; i < input.length; i += 1) {
    const code = input.charCodeAt(i)
    h1 ^= code
    h1 = Math.imul(h1, 0x01000193) >>> 0
    h2 ^= (code + (i & 0xff))
    h2 = Math.imul(h2, 0x85ebca6b) >>> 0
  }
  return h1.toString(16).padStart(8, '0') + h2.toString(16).padStart(8, '0')
}

/**
 * Score how prominently a candidate reader block sits inside the viewport reading band
 * (20%–65% down from the container top). Returns 0 when outside the container viewport.
 */
export function scoreReadingBandOverlap(blockRect, viewportRect, { hovered = false } = {}) {
  if (!blockRect || !viewportRect) return 0
  const vh = viewportRect.bottom - viewportRect.top
  const bh = blockRect.bottom - blockRect.top
  if (vh <= 0 || bh <= 0) return 0

  const visTop = Math.max(blockRect.top, viewportRect.top)
  const visBottom = Math.min(blockRect.bottom, viewportRect.bottom)
  const visHeight = visBottom - visTop
  if (visHeight <= 0) return 0

  const bandTop = viewportRect.top + vh * 0.20
  const bandBottom = viewportRect.top + vh * 0.65
  const bandHeight = Math.max(1, bandBottom - bandTop)
  const bandOverlap = Math.max(0, Math.min(blockRect.bottom, bandBottom) - Math.max(blockRect.top, bandTop))

  const bandCoverage = bandOverlap / Math.min(bh, bandHeight)
  const visibleFraction = visHeight / Math.min(bh, vh)
  const centerY = (visTop + visBottom) * 0.5
  const idealY = viewportRect.top + vh * 0.38
  const centerBonus = Math.max(0, 1 - Math.abs(centerY - idealY) / (vh * 0.65)) * 0.25

  return bandCoverage * 0.65 + visibleFraction * 0.20 + centerBonus + (hovered ? 0.35 : 0)
}

/**
 * Determine crawler species, epigenetic promotion strength, and decay TTL for an attention
 * surface + trigger combination.
 *
 * Species names align with Stet's `crates/stet-vault/src/v8/memome.rs` / Markov crawlers:
 * - `logician`: analysis, contradictions, premise audits
 * - `chiasma`: cross-domain synthesis bridges
 * - `archaeologist`: forgotten threads / older sediment
 * - `wen`: Chinese thought & character paleography glossator (`tools/crawlers/wen.py`)
 */
export function resolveCrawlerRouting({ surface, trigger, dwellMs = 0 }) {
  const safeDwell = Number.isFinite(dwellMs) && dwellMs > 0 ? dwellMs : 0

  if (surface === 'reader') {
    if (trigger === 'highlight') {
      return {
        species: ['chiasma', 'logician', 'wen'],
        baseStrength: 2.5,
        ttlMs: 2 * 60 * 60 * 1_000, // 2h
      }
    }
    const isDeepDwell = safeDwell >= DEFAULT_DEEP_DWELL_MS
    const dwellBoost = Math.min(0.6, Math.floor(safeDwell / 5_000) * 0.15)
    return {
      species: isDeepDwell
        ? ['chiasma', 'archaeologist', 'logician', 'wen']
        : ['chiasma', 'archaeologist', 'wen'],
      baseStrength: Number((1.2 + dwellBoost).toFixed(2)),
      ttlMs: 45 * 60 * 1_000, // 45m
    }
  }

  if (surface === 'composer') {
    if (trigger === 'highlight') {
      return {
        species: ['logician', 'chiasma', 'wen'],
        baseStrength: 2.6,
        ttlMs: 2 * 60 * 60 * 1_000,
      }
    }
    return {
      species: ['logician', 'chiasma', 'wen'],
      baseStrength: 2.1,
      ttlMs: 2 * 60 * 60 * 1_000,
    }
  }

  if (surface === 'prompter') {
    if (trigger === 'highlight') {
      return {
        species: ['logician', 'chiasma', 'wen'],
        baseStrength: 2.4,
        ttlMs: 90 * 60 * 1_000,
      }
    }
    return {
      species: ['logician', 'chiasma', 'wen'],
      baseStrength: 1.9,
      ttlMs: 90 * 60 * 1_000,
    }
  }

  return null
}

/**
 * Extract a concise human-readable label for a `#meme` or `motif` node returned by `search_field`.
 */
export function extractMemeLabel(node) {
  if (!node || typeof node !== 'object') return 'meme'
  let slug = ''
  if (typeof node.meta_json === 'string' && node.meta_json.trim()) {
    try {
      const parsed = JSON.parse(node.meta_json)
      if (typeof parsed?.meme_slug === 'string' && parsed.meme_slug.trim()) {
        slug = parsed.meme_slug.trim()
      } else if (typeof parsed?.motif_slug === 'string' && parsed.motif_slug.trim()) {
        slug = parsed.motif_slug.trim()
      }
    } catch {
      // ignore malformed meta_json
    }
  }
  const raw = slug || String(node.content || '').trim() || String(node.id || '').slice(0, 12)
  return raw.length > 72 ? `${raw.slice(0, 69)}...` : raw
}

/**
 * Build exact `SetMemomeFlagRequest` payloads (matching `crates/stet-vault/src/v8/memome.rs`)
 * from matched `#meme` / `motif` search hits.
 *
 * Strengths stay strictly below `5.0` (`HARD_INHIBIT_STRENGTH`) and use `source: "system"`,
 * so human hard-inhibit flags in the memome always take precedence.
 */
export function planMemomeFlags({
  host = 'dsh',
  surface,
  trigger,
  dwellMs = 0,
  text = '',
  hits = [],
  minScore = DEFAULT_MIN_SCORE,
  maxMemes = DEFAULT_SEARCH_LIMIT,
}) {
  const routing = resolveCrawlerRouting({ surface, trigger, dwellMs })
  if (!routing || !Array.isArray(hits) || hits.length === 0) {
    return { matchedMemes: [], flagRequests: [] }
  }

  const safeHost = String(host || 'dsh').trim().toLowerCase().replace(/[^a-z0-9_-]/g, '') || 'dsh'
  const charLen = normalizeAttentionText(text).length
  const reason = `focus:${safeHost}:${surface}:${trigger} (${charLen}c${dwellMs > 0 ? `, ${Math.round(dwellMs / 1000)}s` : ''})`

  const seenIds = new Set()
  const matchedMemes = []
  const flagRequests = []

  for (const hit of hits) {
    if (matchedMemes.length >= maxMemes) break
    const node = hit?.node
    const id = typeof node?.id === 'string' ? node.id.trim() : ''
    const kind = typeof node?.kind === 'string' ? node.kind : ''
    const score = Number(hit?.score ?? 0)
    if (!id || seenIds.has(id)) continue
    if (kind !== 'meme' && kind !== 'motif') continue
    if (!Number.isFinite(score) || score < minScore) continue

    seenIds.add(id)
    const clampedScore = Math.max(0, Math.min(1, score))
    const scaled = routing.baseStrength * (0.55 + 0.45 * clampedScore)
    const strength = Number(Math.max(0.4, Math.min(4.5, scaled)).toFixed(2))
    const label = extractMemeLabel(node)

    matchedMemes.push({
      id,
      kind,
      label,
      score: Number(clampedScore.toFixed(3)),
      species: routing.species.slice(),
      strength,
      ttl_ms: routing.ttlMs,
    })

    for (const species of routing.species) {
      flagRequests.push({
        target_id: id,
        species,
        polarity: 'promote',
        strength,
        reason,
        ttl_ms: routing.ttlMs,
        source: 'system',
      })
    }
  }

  return { matchedMemes, flagRequests }
}

/**
 * Pure stateful deduplication + rate-limiting gate for attention events.
 */
export class AttentionDedupGate {
  constructor(options = {}) {
    this.dwellWindowMs = options.dwellWindowMs ?? DEDUP_DWELL_WINDOW_MS
    this.highlightWindowMs = options.highlightWindowMs ?? DEDUP_HIGHLIGHT_WINDOW_MS
    this.editWindowMs = options.editWindowMs ?? DEDUP_EDIT_WINDOW_MS
    this.minGapDwellMs = options.minGapDwellMs ?? MIN_EMIT_GAP_DWELL_MS
    this.minGapHighlightMs = options.minGapHighlightMs ?? MIN_EMIT_GAP_HIGHLIGHT_MS
    this.maxEntries = options.maxEntries ?? 256
    this.seen = new Map()
    this.lastEmitAt = 0
  }

  windowFor(trigger) {
    if (trigger === 'highlight') return this.highlightWindowMs
    if (trigger === 'edit') return this.editWindowMs
    return this.dwellWindowMs
  }

  shouldAllow({ surface, trigger, text, now = Date.now() }) {
    const normalized = normalizeAttentionText(text)
    if (normalized.length < MIN_TEXT_CHARS) {
      return { allow: false, reason: 'too_short', normalized, fingerprint: '' }
    }
    const minGap = trigger === 'highlight' ? this.minGapHighlightMs : this.minGapDwellMs
    if (this.lastEmitAt > 0 && now - this.lastEmitAt < minGap) {
      return { allow: false, reason: 'rate_limited', normalized, fingerprint: '' }
    }
    const fp = fingerprintText(surface, trigger, normalized)
    const prev = this.seen.get(fp)
    const windowMs = this.windowFor(trigger)
    if (prev !== undefined && now - prev < windowMs) {
      return { allow: false, reason: 'duplicate', normalized, fingerprint: fp }
    }
    return { allow: true, reason: 'ok', normalized, fingerprint: fp }
  }

  record(fingerprint, now = Date.now()) {
    if (!fingerprint) return
    this.lastEmitAt = now
    this.seen.set(fingerprint, now)
    if (this.seen.size > this.maxEntries) {
      const oldestKey = this.seen.keys().next().value
      if (oldestKey !== undefined) this.seen.delete(oldestKey)
    }
  }
}

/**
 * Resolve active attention surface using "intent beats stale caret focus":
 * If the user is actively scrolling/hovering/highlighting in the reader while the caret
 * remains parked inside the prompter, intent resolves to `reader`.
 */
export function resolveAttentionSurface({
  visible = true,
  windowFocused = true,
  now = Date.now(),
  lastActivityAt = 0,
  idleTimeoutMs = DEFAULT_IDLE_TIMEOUT_MS,
  lastIntentSurface = 'reader',
  lastIntentAt = 0,
  focusedSurface = null,
}) {
  if (!visible || !windowFocused) return 'idle'
  if (lastActivityAt <= 0 || now - lastActivityAt >= idleTimeoutMs) return 'idle'
  if (lastIntentSurface && lastIntentSurface !== 'idle' && lastIntentAt > 0) {
    return lastIntentSurface
  }
  if (focusedSurface && focusedSurface !== 'idle') return focusedSurface
  return 'reader'
}
