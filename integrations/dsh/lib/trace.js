// Reading and querying a Stet trace export. No harness imports here: this file is dependency-free so it can be
// unit-tested with plain `node --test` and reused by any other consumer of the same format.
//
// The format is `stet.trace/1`, written by Stet (src/core/trace/export.ts) through the `trace_write` Tauri command
// into `<app data dir>/trace/current.json`. Everything in it is already local to the author's device; the harness
// only ever reads a snapshot, never the encrypted vault.

import { readFile, stat } from 'node:fs/promises'
import { homedir } from 'node:os'
import { join } from 'node:path'

export const FORMAT = 'stet.trace/1'

/** macOS app-data location for the Stet desktop app (`us.chiasm.stet` in tauri.conf.json). */
export function defaultTracePath() {
  return join(homedir(), 'Library', 'Application Support', 'us.chiasm.stet', 'trace', 'current.json')
}

export class TraceError extends Error {
  constructor(message, code) {
    super(message)
    this.name = 'TraceError'
    this.code = code
  }
}

/**
 * Where to read the trace from: explicit config first, then `STET_TRACE`, then the app-data default.
 * An env var beats the default so a harness can point at an exported copy without editing the profile.
 */
export function resolveTracePath(config = {}, env = process.env) {
  const configured = typeof config.tracePath === 'string' ? config.tracePath.trim() : ''
  if (configured) return configured
  const fromEnv = typeof env.STET_TRACE === 'string' ? env.STET_TRACE.trim() : ''
  if (fromEnv) return fromEnv
  return defaultTracePath()
}

function asArray(value) {
  return Array.isArray(value) ? value : []
}

/** Validate the envelope and normalise every collection to an array. */
export function parseTrace(raw) {
  let doc
  try {
    doc = typeof raw === 'string' ? JSON.parse(raw) : raw
  } catch (e) {
    throw new TraceError(`the trace file is not valid JSON: ${e.message}`, 'BAD_JSON')
  }
  if (!doc || typeof doc !== 'object') throw new TraceError('the trace file is not a JSON object', 'BAD_SHAPE')
  if (doc.format !== FORMAT) {
    throw new TraceError(
      `unsupported trace format ${JSON.stringify(doc.format)}: this module reads ${FORMAT}`,
      'BAD_FORMAT',
    )
  }
  return {
    format: doc.format,
    exported_ms: Number(doc.exported_ms) || 0,
    doc: doc.doc && typeof doc.doc === 'object' ? doc.doc : {},
    paragraphs: asArray(doc.paragraphs),
    bursts: asArray(doc.bursts),
    lineages: asArray(doc.lineages),
    proposals: asArray(doc.proposals),
    taste: doc.taste && typeof doc.taste === 'object' ? doc.taste : {},
    identity: doc.identity && typeof doc.identity === 'object' ? doc.identity : {},
  }
}

/** Read + parse. Raises a TraceError that says exactly what to do when no export exists yet. */
export async function loadTrace(path) {
  let text
  try {
    text = await readFile(path, 'utf8')
  } catch (e) {
    if (e && e.code === 'ENOENT') {
      throw new TraceError(
        `no Stet trace at ${path}. In Stet, choose Settings → "Export trace for the harness" (or set tracePath / ` +
          `STET_TRACE to an exported file), then call again.`,
        'NO_TRACE',
      )
    }
    throw new TraceError(`cannot read ${path}: ${e.message}`, 'READ_FAILED')
  }
  return { trace: parseTrace(text), path }
}

/** File-level facts for `stet_status` without parsing the body. */
export async function traceFileInfo(path) {
  try {
    const st = await stat(path)
    return { exists: true, path, bytes: st.size, modified_ms: Math.round(st.mtimeMs) }
  } catch {
    return { exists: false, path, bytes: 0, modified_ms: 0 }
  }
}

const clip = (text, max) => (text.length <= max ? text : `${text.slice(0, max)}\n… [${text.length - max} more characters]`)

/** One paragraph as a blockquote-free markdown block with its anchor and a compact history tag. */
export function paragraphBlock(p) {
  const flags = []
  const f = p.friction
  if (f && Number(f.bursts) > 0) {
    const bits = [`${f.bursts} bursts`]
    if (Number(f.high_friction_bursts) > 0) bits.push(`${f.high_friction_bursts} high-friction`)
    if (Number(f.chars_del) > 0) bits.push(`−${f.chars_del}/+${Number(f.chars_ins) || 0} chars`)
    if (Number(f.max_stall_ms) > 0) bits.push(`stall ${Math.round(Number(f.max_stall_ms) / 100) / 10}s`)
    flags.push(bits.join(', '))
  }
  const lineageIds = asArray(p.lineage_ids)
  if (lineageIds.length) flags.push(`${lineageIds.length} lineage`)
  if (p.end_kind === 'deleted') flags.push('deleted')
  if (p.end_kind === 'merged') flags.push(`merged into ${p.merged_into || '?'}`)
  if (p.parent_id) flags.push(`split from ${p.parent_id}`)
  const tag = flags.length ? ` · ${flags.join(' · ')}` : ''
  return `[${p.node_id}]${tag}\n${p.text ?? ''}`
}

/** The document as the author sees it, with anchors. `nodeId` narrows to one paragraph and its neighbours. */
export function renderDocument(trace, { nodeId, maxChars = 24000 } = {}) {
  const title = trace.doc.title ? `# ${trace.doc.title}\n\n` : ''
  let paragraphs = trace.paragraphs
  if (nodeId) {
    const idx = paragraphs.findIndex((p) => p.node_id === nodeId)
    if (idx < 0) {
      throw new TraceError(
        `no paragraph ${JSON.stringify(nodeId)} in this trace. Known anchors: ${paragraphs.map((p) => p.node_id).join(', ') || '(none)'}`,
        'NO_NODE',
      )
    }
    paragraphs = paragraphs.slice(Math.max(0, idx - 1), idx + 2)
  }
  const body = paragraphs.map(paragraphBlock).join('\n\n')
  return clip(`${title}${body}`, maxChars)
}

export function lineagesFor(trace, nodeId) {
  return nodeId ? trace.lineages.filter((l) => l.node_id === nodeId) : trace.lineages
}

/** Layer 3: what became what, and what the author refused. */
export function renderLineage(trace, { nodeId, limit = 40 } = {}) {
  const rows = lineagesFor(trace, nodeId)
    .slice()
    .sort((a, b) => Number(b.tx_last ?? 0) - Number(a.tx_last ?? 0))
    .slice(0, limit)
  if (!rows.length) return nodeId ? `No lineage recorded for ${nodeId}.` : 'No lineage recorded yet.'
  return rows
    .map((l) => {
      const head = `### ${l.node_id} · ${l.classification} · ${l.ai_involvement}`
      const intent = l.inferred_intent ? `\nIntent: ${l.inferred_intent}` : ''
      const before = l.before_state ? `\nBefore: ${l.before_state}` : ''
      const after = l.after_state ? `\nAfter: ${l.after_state}` : ''
      return `${head}${intent}${before}${after}`
    })
    .join('\n\n')
}

/** Layer 2: friction. High-friction bursts first, because that is where the author got stuck. */
export function renderBursts(trace, { nodeId, highFrictionOnly = true, limit = 25 } = {}) {
  let rows = trace.bursts.filter((b) => (nodeId ? b.node_id === nodeId : true))
  if (highFrictionOnly) rows = rows.filter((b) => Number(b.high_friction) === 1)
  rows = rows.slice().sort((a, b) => Number(b.t_end_ms ?? 0) - Number(a.t_end_ms ?? 0)).slice(0, limit)
  if (!rows.length) {
    return highFrictionOnly
      ? `No high-friction bursts${nodeId ? ` on ${nodeId}` : ''}. Pass highFrictionOnly:false for the full burst list.`
      : `No bursts${nodeId ? ` on ${nodeId}` : ''} yet.`
  }
  return rows
    .map((b) => {
      const ratio = b.del_ins_ratio === null || b.del_ins_ratio === undefined ? 'n/a' : Number(b.del_ins_ratio).toFixed(2)
      return `- ${b.node_id} tx ${b.tx_first}–${b.tx_last} · closed by ${b.close_reason} · +${b.chars_ins}/−${b.chars_del} chars · del:ins ${ratio} · rewrites ${b.rewrite_count ?? 0} · stall ${b.stall_ms ?? 0}ms · high=${Number(b.high_friction) === 1}`
    })
    .join('\n')
}

/** What the author keeps doing, and what they have forbidden. Rules and mutes are negative constraints. */
export function renderTaste(trace) {
  const taste = trace.taste || {}
  const parts = []
  if (taste.profile_md) parts.push(String(taste.profile_md).trim())
  const traits = asArray(taste.traits)
  if (traits.length) {
    parts.push(
      '**Traits**\n' +
        traits
          .map((t) => `- ${t.scope ? `${t.scope}: ` : ''}${t.statement ?? t.text ?? JSON.stringify(t)}${t.state ? ` (${t.state})` : ''}`)
          .join('\n'),
    )
  }
  const rules = asArray(taste.rules)
  if (rules.length) {
    parts.push('**Author rules (binding)**\n' + rules.map((r) => `- ${r.text ?? JSON.stringify(r)}`).join('\n'))
  }
  return parts.length ? parts.join('\n\n') : 'No taste profile has been built for this document yet.'
}

/** The margin: what was proposed, and — the acceptance signal — what the author actually did with it. */
export function renderProposals(trace, { nodeId, pendingOnly = false, limit = 20 } = {}) {
  let rows = trace.proposals.filter((p) => (nodeId ? p.node_id === nodeId : true))
  if (pendingOnly) rows = rows.filter((p) => p.resolution === null || p.resolution === undefined)
  rows = rows.slice().sort((a, b) => Number(b.created_ms ?? 0) - Number(a.created_ms ?? 0)).slice(0, limit)
  if (!rows.length) return pendingOnly ? 'No pending proposals.' : 'No margin proposals recorded yet.'
  return rows
    .map((p) => {
      const verdict =
        p.resolution === 'accepted'
          ? 'accepted as written'
          : p.resolution === 'modified'
            ? `accepted after the author rewrote it as: ${p.final_text ?? '(empty)'}`
            : p.resolution === 'dismissed'
              ? 'dismissed'
              : 'pending'
      return `- ${p.node_id} · ${verdict}\n  proposed: ${p.proposed_text ?? ''}`
    })
    .join('\n')
}

/** Counts for `stet_status`: everything a caller needs to judge whether the trace is worth reading. */
export function summarize(trace) {
  return {
    doc_id: trace.doc.doc_id ?? null,
    title: trace.doc.title ?? '',
    exported_ms: trace.exported_ms,
    paragraphs: trace.paragraphs.length,
    alive_paragraphs: trace.paragraphs.filter((p) => !p.end_kind).length,
    bursts: trace.bursts.length,
    high_friction_bursts: trace.bursts.filter((b) => Number(b.high_friction) === 1).length,
    lineages: trace.lineages.length,
    proposals: trace.proposals.length,
    pending_proposals: trace.proposals.filter((p) => p.resolution === null || p.resolution === undefined).length,
    taste_traits: asArray(trace.taste?.traits).length,
    author_rules: asArray(trace.taste?.rules).length,
  }
}
