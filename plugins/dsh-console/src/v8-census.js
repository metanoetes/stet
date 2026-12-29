// Genesis Census v1 (`stet-core/v1`) & `.stet.jsonl` Living Credo / Peer Diff helpers.
//
// Pure, synchronous, zero-dependency module:
// - RFC 8785 JSON Canonicalization Scheme (JCS) + deterministic SHA-256 content addressing
//   (`id = hex(SHA-256("stet.node.v1\0" || JCS(unsigned_object)))`, per docs/PROTOCOL.md §3.2).
// - 30 deterministic Tier 1–3 Genesis Census v1 prompts (Tier 1 Calibration & Taste `staged`,
//   Tier 2 Foundations & Tensions `staged`, Tier 3 Inner Chamber `vault_only`).
// - Living Credo (`Credo.md`) builder with `traced` vs `signed` breakdown, and peer `.stet.jsonl`
//   verification diffing under `<slice_context trust="untrusted_peer">`.

import {
  isDshTurnNode,
  nodeProvenance,
  nodeTitle,
  parseArrowMeta,
  parseLocalMeta,
  parseNodeMeta,
} from '../../../packages/ui-shared/src/v8-field.js'

export const GENESIS_CENSUS_ID = 'genesis-census-v1'
export const GENESIS_CENSUS_AUTHOR_PUBKEY = '00'.repeat(32)
export const GENESIS_CENSUS_EPOCH_MS = 1766361600000

/* --------------------------------------------------- RFC 8785 JCS + SHA-256 */

/**
 * Deterministic RFC 8785 JSON Canonicalization Scheme (JCS) serializer.
 * Object keys are ordered lexicographically by UTF-16 code units; whitespace is omitted.
 */
export function canonicalizeJcs(value) {
  if (value === null || typeof value === 'boolean') return JSON.stringify(value)
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) throw new TypeError('JCS forbids non-finite numbers')
    if (Object.is(value, -0)) return '0'
    return JSON.stringify(value)
  }
  if (typeof value === 'string') return JSON.stringify(value)
  if (Array.isArray(value)) {
    return `[${value.map((item) => canonicalizeJcs(item === undefined ? null : item)).join(',')}]`
  }
  if (typeof value === 'object') {
    const keys = Object.keys(value)
      .filter((key) => value[key] !== undefined)
      .sort()
    const parts = keys.map((key) => `${JSON.stringify(key)}:${canonicalizeJcs(value[key])}`)
    return `{${parts.join(',')}}`
  }
  throw new TypeError(`Unsupported JCS value of type ${typeof value}`)
}

const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
])

function utf8Bytes(str) {
  if (typeof TextEncoder === 'function') return new TextEncoder().encode(str)
  const out = []
  for (let i = 0; i < str.length; i += 1) {
    let c = str.charCodeAt(i)
    if (c < 0x80) out.push(c)
    else if (c < 0x800) out.push(0xc0 | (c >> 6), 0x80 | (c & 0x3f))
    else if (c >= 0xd800 && c <= 0xdbff && i + 1 < str.length) {
      const c2 = str.charCodeAt(i + 1)
      i += 1
      c = 0x10000 + (((c & 0x3ff) << 10) | (c2 & 0x3ff))
      out.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 0x3f), 0x80 | ((c >> 6) & 0x3f), 0x80 | (c & 0x3f))
    } else out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 0x3f), 0x80 | (c & 0x3f))
  }
  return new Uint8Array(out)
}

/** Synchronous SHA-256 hex digest over a UTF-8 string. */
export function sha256Hex(input) {
  const msg = utf8Bytes(input)
  const bitLenHi = Math.floor((msg.length * 8) / 0x100000000)
  const bitLenLo = (msg.length * 8) >>> 0
  const padLen = ((msg.length + 9 + 63) & ~63)
  const buf = new Uint8Array(padLen)
  buf.set(msg)
  buf[msg.length] = 0x80
  const dv = new DataView(buf.buffer)
  dv.setUint32(padLen - 8, bitLenHi, false)
  dv.setUint32(padLen - 4, bitLenLo, false)

  let h0 = 0x6a09e667
  let h1 = 0xbb67ae85
  let h2 = 0x3c6ef372
  let h3 = 0xa54ff53a
  let h4 = 0x510e527f
  let h5 = 0x9b05688c
  let h6 = 0x1f83d9ab
  let h7 = 0x5be0cd19
  const w = new Uint32Array(64)
  const rotr = (x, n) => (x >>> n) | (x << (32 - n))

  for (let offset = 0; offset < padLen; offset += 64) {
    for (let i = 0; i < 16; i += 1) w[i] = dv.getUint32(offset + i * 4, false)
    for (let i = 16; i < 64; i += 1) {
      const s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3)
      const s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10)
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0
    }
    let a = h0; let b = h1; let c = h2; let d = h3
    let e = h4; let f = h5; let g = h6; let h = h7
    for (let i = 0; i < 64; i += 1) {
      const S1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)
      const ch = (e & f) ^ (~e & g)
      const temp1 = (h + S1 + ch + SHA256_K[i] + w[i]) >>> 0
      const S0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)
      const maj = (a & b) ^ (a & c) ^ (b & c)
      const temp2 = (S0 + maj) >>> 0
      h = g; g = f; f = e; e = (d + temp1) >>> 0
      d = c; c = b; b = a; a = (temp1 + temp2) >>> 0
    }
    h0 = (h0 + a) >>> 0; h1 = (h1 + b) >>> 0; h2 = (h2 + c) >>> 0; h3 = (h3 + d) >>> 0
    h4 = (h4 + e) >>> 0; h5 = (h5 + f) >>> 0; h6 = (h6 + g) >>> 0; h7 = (h7 + h) >>> 0
  }
  return [h0, h1, h2, h3, h4, h5, h6, h7].map((word) => word.toString(16).padStart(8, '0')).join('')
}

/**
 * Compute a `stet-core/v1` content-addressed ID (`domainTag || "\0" || JCS(unsignedPayload)`).
 */
export function computeJcsRecordId(domainTag, unsignedPayload) {
  return sha256Hex(`${domainTag}\0${canonicalizeJcs(unsignedPayload)}`)
}

/* ------------------------------------------- 30 Genesis Census v1 Prompts */

export const CENSUS_TIERS = Object.freeze([
  Object.freeze({
    tier: 1,
    slug: 'calibration',
    title: 'Tier 1: Calibration & Taste',
    defaultVisibility: 'staged',
    description: 'Epistemic posture, aesthetic instincts, what earns trust, and how you prefer feedback (staged by default).',
  }),
  Object.freeze({
    tier: 2,
    slug: 'foundations',
    title: 'Tier 2: Foundations & Tensions',
    defaultVisibility: 'staged',
    description: 'Agency, craft vs. utility, institutions, era blindspots, and reversed convictions (staged by default).',
  }),
  Object.freeze({
    tier: 3,
    slug: 'inner_chamber',
    title: 'Tier 3: Inner Chamber',
    defaultVisibility: 'vault_only',
    description: 'Personal vows, private fears, zero-applause work, and formative friction (locked vault_only by default).',
  }),
])

const RAW_PROMPTS = [
  // Tier 1: Calibration & Taste (10 prompts, default 'staged')
  [1, 'T1.01', 'Epistemic Trust', 'What earns your intellectual trust fastest in an unfamiliar writer or thinker?',
    ['Concrete skin-in-the-game & falsifiable claims', 'Careful steelmanning of rival positions']],
  [1, 'T1.02', 'Feedback Posture', 'When an editor or AI critiques your draft, what pushback sharpens your thinking versus derails it?',
    ['Point out hidden contradictions & weak premises', 'Suggest structural cuts without rewriting my voice']],
  [1, 'T1.03', 'Prose Compression', 'Which quality matters more in writing you return to: compression that trusts the reader, or exhaustive clarity?',
    ['Dense compression that rewards re-reading', 'Explicit step-by-step clarity with zero ambiguity']],
  [1, 'T1.04', 'Boredom Signal', 'What recurring trope or tone in contemporary writing makes you close the tab immediately?',
    ['Hedged consensus throat-clearing with no thesis', 'Performative certainty outrunning the evidence']],
  [1, 'T1.05', 'Uncertainty Boundary', 'How should a writer mark the boundary between hard-won conviction and live speculation?',
    ['Separate load-bearing axioms from open bets explicitly', 'Let confidence show through precision of examples']],
  [1, 'T1.06', 'Revision Instinct', 'When a draft feels wrong, what is your most reliable first editorial move?',
    ['Cut the opening throat-clearing until the real claim appears', 'Start a clean sibling branch and rewrite from memory']],
  [1, 'T1.07', 'Productive Disagreement', 'What distinguishes a generative contradiction from sterile polemic?',
    ['Both sides agree on the test that would prove them wrong', 'Disagreement surfaces a deeper unstated value trade-off']],
  [1, 'T1.08', 'AI Authorship Line', 'Where do you draw the strict boundary between welcome AI scaffolding and authorship you refuse to delegate?',
    ['AI may interrogate, retrieve, and challenge — never draft my canon sentences', 'AI may propose local line edits if every acceptance is explicitly curated']],
  [1, 'T1.09', 'Evidence Floor', 'Which form of witness moves your priors most decisively when stakes are real?',
    ['A working artifact or lived track record under constraint', 'Mechanistic explanation paired with historical base rates']],
  [1, 'T1.10', 'Benchmark of Depth', 'What quality separates enduring foundational work from clever commentary in your field?',
    ['New primitives that compress previously disconnected problems', 'Honest accounting of failure modes others sweep aside']],

  // Tier 2: Foundations & Tensions (10 prompts, default 'staged')
  [2, 'T2.01', 'Agency vs. Structure', 'Where do people around you systematically misjudge structural constraint versus individual agency?',
    ['Overestimating short-term freedom while underestimating multi-year agency', 'Blaming incentives for choices that mostly require courage']],
  [2, 'T2.02', 'Beauty vs. Utility', 'When craft elegance and shipping velocity collide, what rule decides which yields?',
    ['Keep data invariants & boundaries uncompromising; iterate rough surfaces', 'Ship the smallest end-to-end truth first, then refine ruthlessly']],
  [2, 'T2.03', 'Institutional Renewal', 'How do obsolete institutions actually get replaced when reform stalls?',
    ['Small verifiable protocols & exit paths that make the old gatekeeper irrelevant', 'High-trust counter-institutions with strict standards of entry']],
  [2, 'T2.04', 'Era Blindspot', 'Which consensus habit of this decade will look most provincial thirty years from now?',
    ['Treating algorithmic feeds & engagement metrics as public discourse', 'Outsourcing personal judgment and voice to frictionless synthesis']],
  [2, 'T2.05', 'Reversed Conviction', 'When you have genuinely reversed a major belief, what actually caused the turn?',
    ['First-hand collision with a reality my model could not explain away', 'A single steelmanned counterexample that broke a hidden premise']],
  [2, 'T2.06', 'Technology & Attention', 'What human capacity is most endangered by zero-friction generation, and how should tools defend it?',
    ['Sustained negative-space wrestling before premature closure', 'Cryptographic & cultural distinction between lived craft and synthetic flood']],
  [2, 'T2.07', 'Scale vs. Coherence', 'Why do most intellectual and creative communities dilute as they scale?',
    ['Replacing shared taste & work proofs with status signaling', 'Optimizing for legibility to newcomers over depth among practitioners']],
  [2, 'T2.08', 'Truth vs. Legibility', 'Where does making an idea legible to metrics destroy the very thing that made it true?',
    ['Reducing tacit judgment & mentorship to standardized rubrics', 'Flattening productive minority dissent into averaged consensus']],
  [2, 'T2.09', 'Live Dialectic', 'Which pair of competing goods do you refuse to collapse into a single slogan?',
    ['Radical local privacy paired with open verifiable public discourse', 'Deep reverence for tradition paired with unsentimental invention']],
  [2, 'T2.10', 'Craft Invariant', 'What non-obvious invariant in serious work do amateurs routinely treat as optional?',
    ['Preserving negative space — knowing what you rejected and why', 'Owning the full feedback loop from first draft to real-world failure']],

  // Tier 3: Inner Chamber (10 prompts, default 'vault_only')
  [3, 'T3.01', 'Zero-Applause Work', 'What would you spend five years writing or building even if it could never carry your name?',
    ['A quiet tool or body of notes that outlives my own career', 'Mastering one hard craft strictly for the people closest to me']],
  [3, 'T3.02', 'Private Vow', 'What personal line in the sand governs your choices when status or money pushes the other way?',
    ['Never publish or sign a claim I would not defend under cross-examination', 'Never trade sovereign time and inner honesty for institutional applause']],
  [3, 'T3.03', 'Gradual Drift Fear', 'Which part of your voice or character are you most vigilant against losing gradually without noticing?',
    ['The willingness to look foolish while pursuing an unfashionable question', 'Unperformed tenderness and presence outside productive output']],
  [3, 'T3.04', 'Unpaid Intellectual Debt', 'What debt to a teacher, writer, or tradition do you feel most obligated to carry forward?',
    ['Passing on uncompromising standards without bitterness or gatekeeping', 'Finishing an inquiry my predecessors opened but could not complete']],
  [3, 'T3.05', 'Formative Friction', 'What kind of failure or setback taught you something comfort never could?',
    ['Building the wrong thing convincingly until reality forced a clean slate', 'Losing external validation and discovering which convictions remained']],
  [3, 'T3.06', 'Avoidance Audit', 'Why are you holding back on the one essay or commitment you keep postponing?',
    ['Finishing it would make an irreversible claim I must then live up to', 'The honest version contradicts the persona people currently reward me for']],
  [3, 'T3.07', 'Recurring Mental Rut', 'What loop in your private drafts do you most want an honest mirror to interrupt?',
    ['Over-architecting meta-frameworks to delay making a vulnerable first claim', 'Re-litigating old arguments instead of moving to the next frontier']],
  [3, 'T3.08', 'Halved Horizon', 'If your remaining creative window were halved tomorrow, what obligation would you drop first?',
    ['Defensive maintenance work done only to keep options open', 'Arguments with audiences I have no real desire to persuade']],
  [3, 'T3.09', 'Solitude Truth', 'What truth is obvious to you in solitude that you still soften in polite company?',
    ['Most busywork is consensual distraction from a handful of decisive questions', 'Depth requires deliberate exclusion of 99% of ambient noise']],
  [3, 'T3.10', 'Single Surviving Claim', 'If your body of work reduced to one verifiable sentence backed by how you lived, what direction should it point?',
    ['Left clearer primitives and truer witnesses than I inherited', 'Kept human judgment, honesty, and craft sovereign under pressure']],
]

function buildPromptEntry(raw, idx) {
  const [tier, code, topic, prompt, [optAText, optBText]] = raw
  const tierMeta = CENSUS_TIERS.find((item) => item.tier === tier)
  const unsignedNode = {
    v: 1,
    record: 'node',
    kind: 'block',
    author_pubkey: GENESIS_CENSUS_AUTHOR_PUBKEY,
    author_role: 'human',
    parent_id: null,
    span: null,
    content: prompt,
    meta: {
      census_id: GENESIS_CENSUS_ID,
      census_code: code,
      census_role: 'prompt',
      census_tier: tier,
      topic,
    },
    created_at: GENESIS_CENSUS_EPOCH_MS + idx,
  }
  const id = computeJcsRecordId('stet.node.v1', unsignedNode)
  const options = [
    ['a', 'Option A', optAText],
    ['b', 'Option B', optBText],
  ].map(([key, label, text]) => {
    const unsignedOption = {
      v: 1,
      record: 'node',
      kind: 'block',
      author_pubkey: GENESIS_CENSUS_AUTHOR_PUBKEY,
      author_role: 'human',
      parent_id: id,
      span: null,
      content: text,
      meta: {
        census_id: GENESIS_CENSUS_ID,
        census_code: code,
        census_role: 'option',
        census_option_key: key,
        census_prompt_jcs_id: id,
      },
      created_at: GENESIS_CENSUS_EPOCH_MS + idx,
    }
    return Object.freeze({
      key,
      label,
      text,
      id: computeJcsRecordId('stet.node.v1', unsignedOption),
      unsignedNode: Object.freeze(unsignedOption),
    })
  })

  return Object.freeze({
    index: idx + 1,
    tier,
    tierTitle: tierMeta ? tierMeta.title : `Tier ${tier}`,
    defaultVisibility: tierMeta ? tierMeta.defaultVisibility : 'staged',
    code,
    topic,
    prompt,
    id,
    unsignedNode: Object.freeze(unsignedNode),
    options: Object.freeze(options),
  })
}

export const GENESIS_CENSUS_PROMPTS = Object.freeze(RAW_PROMPTS.map(buildPromptEntry))

export const GENESIS_CENSUS_MANIFEST = (() => {
  const unsignedManifest = {
    v: 1,
    record: 'node',
    kind: 'motif',
    author_pubkey: GENESIS_CENSUS_AUTHOR_PUBKEY,
    author_role: 'human',
    parent_id: null,
    span: null,
    content: 'Genesis Census v1 — 30 content-addressed epistemic, foundational, and inner-chamber prompts.',
    meta: {
      stet_profile: 'census.v1',
      census_id: GENESIS_CENSUS_ID,
      version: 1,
      prompt_ids: GENESIS_CENSUS_PROMPTS.map((entry) => entry.id),
    },
    created_at: GENESIS_CENSUS_EPOCH_MS,
  }
  return Object.freeze({
    id: computeJcsRecordId('stet.node.v1', unsignedManifest),
    title: 'Genesis Census v1',
    version: 1,
    prompts: GENESIS_CENSUS_PROMPTS,
    unsignedNode: Object.freeze(unsignedManifest),
  })
})()

const PROMPT_BY_CODE = new Map(GENESIS_CENSUS_PROMPTS.map((entry) => [entry.code, entry]))
const PROMPT_BY_ID = new Map(GENESIS_CENSUS_PROMPTS.map((entry) => [entry.id, entry]))

export function findCensusPrompt(codeOrId) {
  return PROMPT_BY_CODE.get(codeOrId) || PROMPT_BY_ID.get(codeOrId) || null
}

/**
 * Index existing Census activity (prompt anchors, option nodes, votes, stated answers, forks, essays)
 * from a normalized `field_state`.
 */
export function indexCensusResponses(state) {
  const nodes = Array.isArray(state?.nodes) ? state.nodes : []
  const arrows = Array.isArray(state?.arrows) ? state.arrows : []
  const byCode = new Map()
  for (const prompt of GENESIS_CENSUS_PROMPTS) {
    byCode.set(prompt.code, {
      prompt,
      promptNode: null,
      optionNodes: {},
      votes: {}, // { a: 'prefers'|'rejects', b: ... }
      answers: [],
      forks: [],
      essays: [],
    })
  }

  const nodeCodeMap = new Map()
  const optionKeyByNodeId = new Map()

  for (const node of nodes) {
    const local = { ...parseNodeMeta(node), ...(node && typeof node.meta === 'object' ? node.meta : {}), ...parseLocalMeta(node) }
    const code = local.census_code || (local.census_prompt_jcs_id && PROMPT_BY_ID.get(local.census_prompt_jcs_id)?.code)
    if (!code || !byCode.has(code)) continue
    const bucket = byCode.get(code)
    nodeCodeMap.set(node.id, code)
    const role = local.census_role
    if (role === 'prompt') {
      bucket.promptNode = node
    } else if (role === 'option' && (local.census_option_key === 'a' || local.census_option_key === 'b')) {
      bucket.optionNodes[local.census_option_key] = node
      optionKeyByNodeId.set(node.id, { code, key: local.census_option_key })
    } else if (role === 'fork') {
      bucket.forks.push(node)
    } else if (local.essay === true) {
      bucket.essays.push(node)
    } else if (role === 'answer') {
      bucket.answers.push(node)
    }
  }

  for (const arrow of arrows) {
    if (arrow.status === 'pruned') continue
    if (arrow.role === 'preference' && (arrow.type === 'prefers' || arrow.type === 'rejects')) {
      const opt = optionKeyByNodeId.get(arrow.target_id)
      if (opt && byCode.has(opt.code)) {
        byCode.get(opt.code).votes[opt.key] = arrow.type
      }
      const meta = parseArrowMeta(arrow)
      if (meta.census_code && (meta.census_option_key === 'a' || meta.census_option_key === 'b') && byCode.has(meta.census_code)) {
        byCode.get(meta.census_code).votes[meta.census_option_key] = arrow.type
      }
    }
  }

  let answeredCount = 0
  for (const bucket of byCode.values()) {
    bucket.answers.sort((a, b) => (Number(b.created_at) || 0) - (Number(a.created_at) || 0))
    bucket.forks.sort((a, b) => (Number(b.created_at) || 0) - (Number(a.created_at) || 0))
    const hasActivity = Object.keys(bucket.votes).length > 0
      || bucket.answers.length > 0
      || bucket.forks.length > 0
      || bucket.essays.length > 0
    bucket.answered = hasActivity
    if (hasActivity) answeredCount += 1
  }

  return { byCode, answeredCount, totalCount: GENESIS_CENSUS_PROMPTS.length }
}

/* --------------------------------------- Living Credo & `.stet.jsonl` Diff */

/**
 * Build the Living Credo Markdown card and provenance breakdown from `field_state` and `export_jsonl`.
 */
export function buildLivingCredo(state, exportResult) {
  const nodes = Array.isArray(state?.nodes) ? state.nodes : []
  const arrows = Array.isArray(state?.arrows) ? state.arrows : []
  const authorPubkey = exportResult?.author_pubkey || state?.author_pubkey || 'local-author'

  const records = Array.isArray(exportResult?.records)
    ? exportResult.records
    : (typeof exportResult?.jsonl === 'string' && exportResult.jsonl.trim() !== ''
      ? exportResult.jsonl.trim().split('\n').map((line) => {
        try { return JSON.parse(line) } catch { return null }
      }).filter(Boolean)
      : [])

  const publicNodes = nodes.filter((node) => node.visibility === 'public' && !isDshTurnNode(node))
  const stagedCount = nodes.filter((node) => node.visibility === 'staged' && !isDshTurnNode(node)).length
  const vaultOnlyCount = nodes.filter((node) => node.visibility === 'vault_only').length

  // Count traced vs signed across exported/public nodes
  const sourceNodes = publicNodes.length > 0
    ? publicNodes
    : records.filter((rec) => rec && (rec.record === 'node' || typeof rec.content === 'string'))

  let tracedCount = 0
  let signedCount = 0
  for (const item of sourceNodes) {
    const hasTrace = (item.meta && item.meta.trace && item.meta.trace.schema === 'stet.trace.v1')
      || nodeProvenance(item) === 'traced'
    if (hasTrace) tracedCount += 1
    else signedCount += 1
  }

  const lines = [
    '# Living Credo',
    '',
    `- **Author pubkey:** \`${authorPubkey}\``,
    `- **Wire records (\`stet-core/v1\`):** ${exportResult?.record_count ?? records.length} public records (${tracedCount} \`traced\`, ${signedCount} \`signed\`)`,
    `- **Local boundary:** ${stagedCount} \`staged\` cooling off · ${vaultOnlyCount} \`vault_only\` permanently withheld`,
    '',
    '> *"Here are my public foundations, votes, and open tensions — fork or contradict any node by content-addressed ID."*',
    '',
  ]

  if (sourceNodes.length === 0) {
    lines.push('_No public nodes exported yet. Flip staged essays, claims, or Tier 1–2 Census answers to `public` to publish them in your Living Credo._')
  } else {
    lines.push('## Public Foundations & Claims', '')
    for (const item of sourceNodes.slice(0, 24)) {
      const hasTrace = (item.meta && item.meta.trace && item.meta.trace.schema === 'stet.trace.v1')
        || nodeProvenance(item) === 'traced'
      const badge = hasTrace ? '[traced]' : '[signed]'
      const local = parseLocalMeta(item)
      const codePrefix = local.census_code ? `${local.census_code} · ` : ''
      const title = nodeTitle(item, 96)
      lines.push(`- **${badge}** ${codePrefix}${title} (\`${String(item.id || '').slice(0, 14)}…\`)`)
    }
  }

  const publicIds = new Set(sourceNodes.map((n) => n.id).filter(Boolean))
  const tensions = arrows.filter((a) =>
    a.status === 'canon'
    && (a.type === 'contradicts' || a.type === 'synthesizes' || a.type === 'prefers')
    && (publicIds.size === 0 || (publicIds.has(a.source_id) && publicIds.has(a.target_id))))

  if (tensions.length > 0) {
    lines.push('', '## Attested Arrows & Open Tensions', '')
    for (const arrow of tensions.slice(0, 15)) {
      lines.push(`- \`${arrow.role}.${arrow.type}\`: \`${String(arrow.source_id).slice(0, 12)}…\` → \`${String(arrow.target_id).slice(0, 12)}…\``)
    }
  }

  return {
    authorPubkey,
    recordCount: exportResult?.record_count ?? records.length,
    publicNodeCount: exportResult?.public_node_count ?? sourceNodes.length,
    tracedCount,
    signedCount,
    stagedCount,
    vaultOnlyCount,
    markdown: lines.join('\n'),
    jsonl: typeof exportResult?.jsonl === 'string' ? exportResult.jsonl : '',
  }
}

function extractNodeCensusTag(node) {
  const meta = { ...parseNodeMeta(node), ...(node && typeof node.meta === 'object' ? node.meta : {}), ...parseLocalMeta(node) }
  const code = meta.census_code || (meta.census_prompt_jcs_id && PROMPT_BY_ID.get(meta.census_prompt_jcs_id)?.code) || null
  return {
    code,
    role: meta.census_role || null,
    optionKey: meta.census_option_key || null,
  }
}

/**
 * Compare a verified `import_jsonl` peer slice against local `field_state` under `trust = "untrusted_peer"`.
 */
export function diffPeerImport(localState, imported) {
  const peerNodes = Array.isArray(imported?.nodes) ? imported.nodes : []
  const peerArrows = Array.isArray(imported?.arrows) ? imported.arrows : []
  const localNodes = Array.isArray(localState?.nodes) ? localState.nodes : []
  const localArrows = Array.isArray(localState?.arrows) ? localState.arrows : []

  const localById = new Map(localNodes.map((node) => [node.id, node]))
  const localCensus = indexCensusResponses(localState)

  const agreements = []
  const tensions = []
  const peerOnlyAnswers = []

  const peerById = new Map(peerNodes.map((node) => [node.id, node]))
  const peerOptionById = new Map()

  for (const node of peerNodes) {
    const tag = extractNodeCensusTag(node)
    if (tag.code && tag.role === 'option' && tag.optionKey) {
      peerOptionById.set(node.id, { code: tag.code, key: tag.optionKey })
    }
    if (localById.has(node.id) && tag.role !== 'prompt' && tag.role !== 'option') {
      agreements.push({
        kind: 'identical_node',
        label: `Shared content-addressed node: ${nodeTitle(node, 72)}`,
        nodeId: node.id,
      })
    } else if (tag.code && (tag.role === 'answer' || tag.role === 'fork')) {
      const localBucket = localCensus.byCode.get(tag.code)
      if (!localBucket || !localBucket.answered) {
        peerOnlyAnswers.push({
          code: tag.code,
          topic: localBucket?.prompt?.topic || tag.code,
          content: node.content || '',
          nodeId: node.id,
          provenance: (node.meta?.trace?.schema === 'stet.trace.v1' || nodeProvenance(node) === 'traced') ? 'traced' : 'signed',
        })
      } else if (localBucket.answers.length > 0) {
        const localAns = localBucket.answers[0]
        if (String(localAns.content || '').trim() === String(node.content || '').trim()) {
          agreements.push({
            kind: 'census_match',
            label: `${tag.code} (${localBucket.prompt.topic}): matching stated position`,
            nodeId: node.id,
          })
        } else {
          tensions.push({
            kind: 'census_divergence',
            label: `${tag.code} (${localBucket.prompt.topic}): divergent stated positions`,
            yours: nodeTitle(localAns, 80),
            peer: nodeTitle(node, 80),
            nodeId: node.id,
          })
        }
      }
    } else if (!tag.code && !localById.has(node.id)) {
      peerOnlyAnswers.push({
        code: null,
        topic: 'Peer claim',
        content: node.content || '',
        nodeId: node.id,
        provenance: (node.meta?.trace?.schema === 'stet.trace.v1' || nodeProvenance(node) === 'traced') ? 'traced' : 'signed',
      })
    }
  }

  for (const arrow of peerArrows) {
    if (arrow.role === 'preference' && (arrow.type === 'prefers' || arrow.type === 'rejects')) {
      const opt = peerOptionById.get(arrow.target_id)
      if (opt) {
        const localBucket = localCensus.byCode.get(opt.code)
        const myVote = localBucket?.votes?.[opt.key]
        if (myVote) {
          if (myVote === arrow.type) {
            agreements.push({
              kind: 'census_vote_agree',
              label: `${opt.code} (${localBucket.prompt.topic}) Option ${opt.key.toUpperCase()}: both ${arrow.type}`,
              arrowId: arrow.id,
            })
          } else {
            tensions.push({
              kind: 'census_vote_clash',
              label: `${opt.code} (${localBucket.prompt.topic}) Option ${opt.key.toUpperCase()}: you ${myVote}, peer ${arrow.type}`,
              arrowId: arrow.id,
            })
          }
        } else if (localBucket) {
          const otherKey = opt.key === 'a' ? 'b' : 'a'
          const myOtherVote = localBucket.votes?.[otherKey]
          if (myOtherVote === 'prefers' && arrow.type === 'prefers') {
            tensions.push({
              kind: 'census_option_split',
              label: `${opt.code} (${localBucket.prompt.topic}): you prefer Option ${otherKey.toUpperCase()}, peer prefers Option ${opt.key.toUpperCase()}`,
              arrowId: arrow.id,
            })
          }
        }
      }
    } else if (arrow.type === 'contradicts') {
      const src = peerById.get(arrow.source_id) || localById.get(arrow.source_id)
      const tgt = localById.get(arrow.target_id) || peerById.get(arrow.target_id)
      tensions.push({
        kind: 'contradicts',
        label: `Contradicts: “${src ? nodeTitle(src, 48) : arrow.source_id.slice(0, 12)}” ⊥ “${tgt ? nodeTitle(tgt, 48) : arrow.target_id.slice(0, 12)}”`,
        arrowId: arrow.id,
      })
    } else if (arrow.type === 'supports' && (localById.has(arrow.target_id) || localArrows.some((a) => a.id === arrow.id))) {
      const tgt = localById.get(arrow.target_id) || peerById.get(arrow.target_id)
      agreements.push({
        kind: 'supports',
        label: `Peer supports: “${tgt ? nodeTitle(tgt, 56) : arrow.target_id.slice(0, 12)}”`,
        arrowId: arrow.id,
      })
    }
  }

  return {
    trust: 'untrusted_peer',
    peerPubkey: imported?.peer_pubkey || 'unknown-peer',
    verifiedCount: Number(imported?.verified_count) || 0,
    invalidLines: Array.isArray(imported?.invalid_lines) ? imported.invalid_lines : [],
    delegationCount: Array.isArray(imported?.delegations) ? imported.delegations.length : 0,
    attestationCount: Array.isArray(imported?.attestations) ? imported.attestations.length : 0,
    agreements,
    tensions,
    peerOnlyAnswers,
  }
}
