// Genesis Census v1, RFC 8785 (JCS) canonicalizer, `.stet.jsonl` export/import, and Peer Credo
// diff engine for `@stet/desktop`.
//
// When `stet daemon` natively serves `census_state`, `export_jsonl`, or `credo_diff`, the desktop
// host delegates straight to the daemon. When running against a baseline `stet-vaultd` socket
// (Stage 1 RPC surface) or evaluating untrusted peer `.stet.jsonl` slices locally, these pure
// functions synthesize the exact protocol-compliant subgraphs and Credo comparisons.

import { createHash } from 'node:crypto'

export const GENESIS_CENSUS_PROFILE = 'census.v1'
export const GENESIS_CENSUS_VERSION = '1.0.0'
export const GENESIS_CENSUS_TITLE = 'Genesis Census v1'

/**
 * RFC 8785 JSON Canonicalization Scheme (JCS): UTF-16 code-unit sorted keys, compact literals.
 */
export function canonicalizeJcs(value) {
  if (value === null || typeof value === 'boolean') {
    return JSON.stringify(value)
  }
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) {
      throw new TypeError('JCS does not allow non-finite numbers')
    }
    return Object.is(value, -0) ? '0' : JSON.stringify(value)
  }
  if (typeof value === 'string') {
    return JSON.stringify(value)
  }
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
  throw new TypeError(`Unsupported JCS type: ${typeof value}`)
}

export function domainContentId(domainTag, unsignedPayload) {
  const jcsBytes = Buffer.from(canonicalizeJcs(unsignedPayload), 'utf8')
  return createHash('sha256')
    .update(Buffer.from(`${domainTag}\0`, 'utf8'))
    .update(jcsBytes)
    .digest('hex')
}

const RAW_PROMPTS = [
  // Tier 1: Calibration & Taste (10 prompts — default visibility: staged, 1-click flip to public)
  {
    slug: 't1-epistemic-trust',
    tier: 1,
    tierLabel: 'Calibration & Taste',
    defaultVisibility: 'staged',
    prompt: 'What earns your intellectual trust within two paragraphs, and what immediately loses it?',
    options: [
      'Concrete contact with primary reality and willingness to name disconfirming evidence.',
      'Skin in the game: scars from having tested the claim at personal cost.',
    ],
  },
  {
    slug: 't1-aesthetic-instinct',
    tier: 1,
    tierLabel: 'Calibration & Taste',
    defaultVisibility: 'staged',
    prompt: 'Describe an aesthetic quality you return to across prose, tools, or spaces — and one cliché that repels you.',
    options: [
      'Quiet structural density: every joint visible, zero ornamental filler.',
      'Playful abundance and texture over sterile minimalism.',
    ],
  },
  {
    slug: 't1-feedback-posture',
    tier: 1,
    tierLabel: 'Calibration & Taste',
    defaultVisibility: 'staged',
    prompt: 'When an editor or AI reads your rough draft, what intervention helps you think and what ruins your voice?',
    options: [
      'Point at the weakest load-bearing premise; never rewrite my sentences for me.',
      'Offer sharp counterexamples and missing citations while leaving cadence untouched.',
    ],
  },
  {
    slug: 't1-productive-boredom',
    tier: 1,
    tierLabel: 'Calibration & Taste',
    defaultVisibility: 'staged',
    prompt: 'Which consensus topic in your field bores you because the real question lies orthogonally elsewhere?',
    options: [
      'Incremental benchmark horse-races that ignore human agency and institutional memory.',
      'Abstract governance debates divorced from working protocol primitives.',
    ],
  },
  {
    slug: 't1-prose-cadence',
    tier: 1,
    tierLabel: 'Calibration & Taste',
    defaultVisibility: 'staged',
    prompt: 'Name a writer, thinker, or builder whose sensibility calibrates your own standard of clarity.',
    options: [
      'Essayists who compress lived technical detail into moral clarity.',
      'System builders whose specifications read like literature.',
    ],
  },
  {
    slug: 't1-ai-boundary',
    tier: 1,
    tierLabel: 'Calibration & Taste',
    defaultVisibility: 'staged',
    prompt: 'Where do you draw the line between cognitive prosthetic and outsourcing the part of thinking that makes it yours?',
    options: [
      'Synthesis and conviction must be human-traced; retrieval and pressure-testing belong to machines.',
      'Any tool is fair game provided the author signs and defends every claim.',
    ],
  },
  {
    slug: 't1-error-preference',
    tier: 1,
    tierLabel: 'Calibration & Taste',
    defaultVisibility: 'staged',
    prompt: 'Given unavoidable error, do you bias toward bold falsifiable hypotheses or cautious high-certainty claims?',
    options: [
      'Bold, crisp conjectures that fail loudly and teach fast.',
      'Slow, durable claims that still hold ten years later.',
    ],
  },
  {
    slug: 't1-conversation-hunger',
    tier: 1,
    tierLabel: 'Calibration & Taste',
    defaultVisibility: 'staged',
    prompt: 'What kind of disagreement leaves you energized rather than drained?',
    options: [
      'Shared premises pushed to radically different conclusions.',
      'Different lived worlds comparing notes without rhetorical posturing.',
    ],
  },
  {
    slug: 't1-signal-vs-noise',
    tier: 1,
    tierLabel: 'Calibration & Taste',
    defaultVisibility: 'staged',
    prompt: 'How do you protect long-horizon attention against algorithmic feeds and urgent trivia?',
    options: [
      'Write before reading; let active problems pull in reading rather than feeds pushing it.',
      'Strict temporal islands of offline composition and archival notebooks.',
    ],
  },
  {
    slug: 't1-taste-signature',
    tier: 1,
    tierLabel: 'Calibration & Taste',
    defaultVisibility: 'staged',
    prompt: 'What small detail in someone’s work quietly signals deep care?',
    options: [
      'Edge cases handled with the same grace as the happy path.',
      'Honest accounting of tradeoffs and limits right in the introduction.',
    ],
  },

  // Tier 2: Foundations & Tensions (10 prompts — default visibility: staged)
  {
    slug: 't2-reversed-belief',
    tier: 2,
    tierLabel: 'Foundations & Tensions',
    defaultVisibility: 'staged',
    prompt: 'State a serious conviction you once held and later reversed — what broke the old model?',
    options: [
      'Direct contact with operational reality overturned an elegant theoretical prior.',
      'Watching incentives compound over years changed my view of human coordination.',
    ],
  },
  {
    slug: 't2-beauty-vs-utility',
    tier: 2,
    tierLabel: 'Foundations & Tensions',
    defaultVisibility: 'staged',
    prompt: 'When beauty and immediate utility collide in a thing you are building, how do you adjudicate?',
    options: [
      'True beauty is compressed long-term utility; ugliness signals an unsolved boundary.',
      'Ship working utility first, then carve away until form catches up.',
    ],
  },
  {
    slug: 't2-era-blindspot',
    tier: 2,
    tierLabel: 'Foundations & Tensions',
    defaultVisibility: 'staged',
    prompt: 'What will future historians see as our era’s most obvious self-inflicted blindspot?',
    options: [
      'Flooding the epistemic commons with unattributed synthetic text while starving provenance.',
      'Mistaking legibility to centralized platforms for genuine social trust.',
    ],
  },
  {
    slug: 't2-institutions',
    tier: 2,
    tierLabel: 'Foundations & Tensions',
    defaultVisibility: 'staged',
    prompt: 'Do enduring breakthroughs come primarily from reforming inherited institutions or founding parallel exits?',
    options: [
      'Credible exit and small sovereign protocols force sclerotic institutions to adapt.',
      'Stewardship inside load-bearing institutions compounds further than perpetual greenfield.',
    ],
  },
  {
    slug: 't2-agency-limits',
    tier: 2,
    tierLabel: 'Foundations & Tensions',
    defaultVisibility: 'staged',
    prompt: 'Where does high-agency voluntarism hit a wall and require surrender, patience, or grace?',
    options: [
      'In relationships, grief, and creative gestation — force destroys what only time ripens.',
      'Agency sets the sail; historical and biological winds still choose the season.',
    ],
  },
  {
    slug: 't2-truth-vs-harmony',
    tier: 2,
    tierLabel: 'Foundations & Tensions',
    defaultVisibility: 'staged',
    prompt: 'When candor threatens social cohesion in a group you care about, what rule governs your speech?',
    options: [
      'Speak the uncomfortable truth privately early before silence turns it into structural rot.',
      'Earn relational standing first so candor lands as loyalty rather than performance.',
    ],
  },
  {
    slug: 't2-protocol-permanence',
    tier: 2,
    tierLabel: 'Foundations & Tensions',
    defaultVisibility: 'staged',
    prompt: 'Should our digital intellectual history be immutable by default, or does human growth require a right to forget?',
    options: [
      'Immutable signed claims paired with explicit supersedes/pruned attestations and private drafts.',
      'Selective permanence: keep drafts ephemeral so public commitments stay deliberate.',
    ],
  },
  {
    slug: 't2-pluralism-anchor',
    tier: 2,
    tierLabel: 'Foundations & Tensions',
    defaultVisibility: 'staged',
    prompt: 'What minimal shared norm allows two minds with incompatible worldviews to collaborate fruitfully?',
    options: [
      'Good-faith steelmanning and verifiable attribution of who claimed what and when.',
      'Shared craft and concrete deliverables that test ideas against reality.',
    ],
  },
  {
    slug: 't2-live-tension',
    tier: 2,
    tierLabel: 'Foundations & Tensions',
    defaultVisibility: 'staged',
    prompt: 'Name an unresolved tension in your own worldview where two principles you endorse pull in opposite directions.',
    options: [
      'Radical openness of ideas vs. protective intimacy required for fragile early thought.',
      'Speed of technological leverage vs. slowness of moral and cultural digestion.',
    ],
  },
  {
    slug: 't2-craft-horizon',
    tier: 2,
    tierLabel: 'Foundations & Tensions',
    defaultVisibility: 'staged',
    prompt: 'If your best work succeeds beyond expectation over twenty years, what second-order hazard must you guard against?',
    options: [
      'A liberating tool calcifying into a new orthodoxy or metric game.',
      'Scale eroding the human intimacy that made the work worth doing.',
    ],
  },

  // Tier 3: Inner Chamber (10 prompts — strictly `vault_only` by default)
  {
    slug: 't3-zero-applause',
    tier: 3,
    tierLabel: 'Inner Chamber',
    defaultVisibility: 'vault_only',
    prompt: 'What would you still spend five years building or writing if zero public applause or status could ever attach to your name?',
    options: [
      'A quiet body of letters, tools, or teachings for the people I directly love.',
      'An honest reckoning with one hard problem purely to know whether it is true.',
    ],
  },
  {
    slug: 't3-fear-of-losing',
    tier: 3,
    tierLabel: 'Inner Chamber',
    defaultVisibility: 'vault_only',
    prompt: 'What faculty, relationship, or inner fidelity are you most afraid of slowly losing without noticing?',
    options: [
      'Unperformative curiosity — the ability to wonder without turning it into output.',
      'Presence with the people closest to me while chasing distant abstractions.',
    ],
  },
  {
    slug: 't3-unpaid-debt',
    tier: 3,
    tierLabel: 'Inner Chamber',
    defaultVisibility: 'vault_only',
    prompt: 'To whom do you owe an intellectual or moral debt that you have never adequately named?',
    options: [
      'An early mentor or parent who bore the cost of my experiments before I had proof.',
      'A friend or rival whose sharp honesty saved me from self-deception.',
    ],
  },
  {
    slug: 't3-private-vow',
    tier: 3,
    tierLabel: 'Inner Chamber',
    defaultVisibility: 'vault_only',
    prompt: 'State one private vow or line you refuse to cross even when incentives make crossing it rational.',
    options: [
      'Never publish words under my signature that I do not actually believe or understand.',
      'Never trade a trusted confidence for leverage, status, or speed.',
    ],
  },
  {
    slug: 't3-formative-wound',
    tier: 3,
    tierLabel: 'Inner Chamber',
    defaultVisibility: 'vault_only',
    prompt: 'How has a formative failure or wound quietly shaped both your sharpest gift and your recurring defense mechanism?',
    options: [
      'Self-reliance forged precision, at the cost of hesitating to ask for help.',
      'Early displacement built empathy across worlds, alongside restlessness.',
    ],
  },
  {
    slug: 't3-avoided-conversation',
    tier: 3,
    tierLabel: 'Inner Chamber',
    defaultVisibility: 'vault_only',
    prompt: 'What conversation with yourself or someone close have you been postponing over the last year?',
    options: [
      'Naming a chapter that has already ended so the next one can honestly begin.',
      'Asking directly for what I need instead of hoping endurance speaks for itself.',
    ],
  },
  {
    slug: 't3-envy-compass',
    tier: 3,
    tierLabel: 'Inner Chamber',
    defaultVisibility: 'vault_only',
    prompt: 'When you feel a flash of creative envy, what unlived possibility in your own life is it pointing toward?',
    options: [
      'Courage to ship raw, unhedged work without hiding behind critique.',
      'Committing wholly to one place, community, or magnum opus.',
    ],
  },
  {
    slug: 't3-solitude-truth',
    tier: 3,
    tierLabel: 'Inner Chamber',
    defaultVisibility: 'vault_only',
    prompt: 'What truth feels obvious to you at 2 a.m. in solitude that daylight busyness tries to talk you out of?',
    options: [
      'Most of my complexity is procrastination around two simple acts of courage.',
      'Time with loved ones is non-fungible and shrinking faster than my roadmap admits.',
    ],
  },
  {
    slug: 't3-forgiveness',
    tier: 3,
    tierLabel: 'Inner Chamber',
    defaultVisibility: 'vault_only',
    prompt: 'What mistake of your younger self are you finally ready to retire without bitterness?',
    options: [
      'Confusing armor and cleverness with strength.',
      'Waiting for external permission to take my own questions seriously.',
    ],
  },
  {
    slug: 't3-letter-forward',
    tier: 3,
    tierLabel: 'Inner Chamber',
    defaultVisibility: 'vault_only',
    prompt: 'Write two sentences to yourself five years from now so future-you can check whether you stayed awake.',
    options: [
      'Check who sits at your table and whether your work still feels like truth-telling.',
      'Measure success by depth of attention and kept promises, not volume.',
    ],
  },
]

const GENESIS_CURATOR_PUBKEY = '0'.repeat(64)
const GENESIS_CREATED_AT = 1766400000000

/**
 * Deterministic, content-addressed Genesis Census v1 prompt definitions (`stet.node.v1` IDs).
 * Because every Prompt node is content-addressed by RFC 8785 JCS, any two peers answering Genesis
 * Census v1 target the exact same canonical `prompt_id`s across machines!
 */
export const GENESIS_CENSUS_PROMPTS = Object.freeze(
  RAW_PROMPTS.map((entry, index) => {
    const unsigned = {
      v: 1,
      record: 'node',
      kind: 'block',
      author_pubkey: GENESIS_CURATOR_PUBKEY,
      author_role: 'human',
      parent_id: null,
      span: null,
      content: entry.prompt,
      meta: {
        census_profile: GENESIS_CENSUS_PROFILE,
        census_slug: entry.slug,
        census_tier: entry.tier,
        census_order: index + 1,
      },
      created_at: GENESIS_CREATED_AT + index,
    }
    const promptId = domainContentId('stet.node.v1', unsigned)
    const optionRecords = entry.options.map((optionText, optIdx) => {
      const optUnsigned = {
        v: 1,
        record: 'node',
        kind: 'block',
        author_pubkey: GENESIS_CURATOR_PUBKEY,
        author_role: 'human',
        parent_id: promptId,
        span: null,
        content: optionText,
        meta: {
          census_profile: GENESIS_CENSUS_PROFILE,
          census_role: 'starter_option',
          census_slug: `${entry.slug}:opt-${optIdx + 1}`,
        },
        created_at: GENESIS_CREATED_AT + index,
      }
      return {
        id: domainContentId('stet.node.v1', optUnsigned),
        index: optIdx,
        content: optionText,
      }
    })
    return Object.freeze({
      id: promptId,
      order: index + 1,
      slug: entry.slug,
      tier: entry.tier,
      tierLabel: entry.tierLabel,
      defaultVisibility: entry.defaultVisibility,
      prompt: entry.prompt,
      options: Object.freeze(optionRecords),
    })
  }),
)

export const GENESIS_MANIFEST_ID = domainContentId('stet.node.v1', {
  v: 1,
  record: 'node',
  kind: 'motif',
  author_pubkey: GENESIS_CURATOR_PUBKEY,
  author_role: 'human',
  parent_id: null,
  span: null,
  content: GENESIS_CENSUS_TITLE,
  meta: {
    stet_profile: GENESIS_CENSUS_PROFILE,
    version: GENESIS_CENSUS_VERSION,
    prompt_ids: GENESIS_CENSUS_PROMPTS.map((p) => p.id),
  },
  created_at: GENESIS_CREATED_AT,
})

function safeParseMeta(metaJson) {
  if (metaJson && typeof metaJson === 'object' && !Array.isArray(metaJson)) return metaJson
  if (typeof metaJson !== 'string' || !metaJson.trim()) return {}
  try {
    const parsed = JSON.parse(metaJson)
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : {}
  } catch {
    return {}
  }
}

/**
 * Derive current `census_state` from a vault's `field_state` (`nodes` + `arrows`) plus any
 * desktop-recorded census responses.
 */
export function computeCensusStateFromField(fieldState = {}, localOverlay = {}) {
  const nodes = Array.isArray(fieldState?.nodes) ? fieldState.nodes : []
  const arrows = Array.isArray(fieldState?.arrows) ? fieldState.arrows : []
  const overlayVis = localOverlay?.visibilityByNode || {}
  const overlayMeta = localOverlay?.metaByNode || {}

  const responsesBySlug = new Map()
  const promptById = new Map(GENESIS_CENSUS_PROMPTS.map((p) => [p.id, p]))
  const promptBySlug = new Map(GENESIS_CENSUS_PROMPTS.map((p) => [p.slug, p]))

  for (const node of nodes) {
    if (!node || typeof node.id !== 'string') continue
    const baseMeta = safeParseMeta(node.meta_json ?? node.meta)
    const extraMeta = overlayMeta[node.id] || {}
    const meta = { ...baseMeta, ...extraMeta }

    let matchedPrompt = null
    if (typeof meta.census_prompt_id === 'string' && promptById.has(meta.census_prompt_id)) {
      matchedPrompt = promptById.get(meta.census_prompt_id)
    } else if (typeof meta.census_slug === 'string' && promptBySlug.has(meta.census_slug)) {
      if (meta.census_role === 'response' || meta.census_mode) {
        matchedPrompt = promptBySlug.get(meta.census_slug)
      }
    } else if (typeof node.parent_id === 'string' && promptById.has(node.parent_id)) {
      matchedPrompt = promptById.get(node.parent_id)
    }

    if (!matchedPrompt) {
      // Also check causal arrows (`replies_to` / `forks_from`) targeting a prompt id.
      for (const arrow of arrows) {
        if (
          arrow.source_id === node.id &&
          (arrow.type === 'replies_to' || arrow.type === 'forks_from' || arrow.type === 'prefers' || arrow.type === 'rejects') &&
          promptById.has(arrow.target_id)
        ) {
          matchedPrompt = promptById.get(arrow.target_id)
          break
        }
      }
    }

    if (matchedPrompt) {
      const existing = responsesBySlug.get(matchedPrompt.slug)
      const createdAt = Number(node.created_at) || 0
      if (!existing || createdAt >= existing.created_at) {
        const effectiveVis = overlayVis[node.id] || node.visibility || matchedPrompt.defaultVisibility
        responsesBySlug.set(matchedPrompt.slug, {
          node_id: node.id,
          prompt_id: matchedPrompt.id,
          slug: matchedPrompt.slug,
          mode: meta.census_mode || 'state',
          stance: meta.census_stance || null,
          option_id: meta.census_option_id || null,
          content: node.content,
          visibility: effectiveVis,
          traced: Boolean(meta.trace && meta.trace.schema === 'stet.trace.v1'),
          trace: meta.trace || null,
          created_at: createdAt,
        })
      }
    }
  }

  const prompts = GENESIS_CENSUS_PROMPTS.map((p) => {
    const response = responsesBySlug.get(p.slug) || null
    return {
      ...p,
      answered: response !== null,
      response,
    }
  })

  const tierSummary = [1, 2, 3].map((tier) => {
    const tierPrompts = prompts.filter((p) => p.tier === tier)
    const answered = tierPrompts.filter((p) => p.answered).length
    return {
      tier,
      label: tierPrompts[0]?.tierLabel || `Tier ${tier}`,
      default_visibility: tierPrompts[0]?.defaultVisibility || 'staged',
      total: tierPrompts.length,
      answered,
    }
  })

  return {
    manifest_id: GENESIS_MANIFEST_ID,
    profile: GENESIS_CENSUS_PROFILE,
    title: GENESIS_CENSUS_TITLE,
    version: GENESIS_CENSUS_VERSION,
    author_pubkey: fieldState?.author_pubkey || null,
    total_count: prompts.length,
    answered_count: responsesBySlug.size,
    tiers: tierSummary,
    prompts,
  }
}

/**
 * Build a verified `.stet.jsonl` stream and Markdown `Credo.md` strictly from `public` nodes
 * (stripping `vault_only`, `staged`, and `obfuscated` nodes and any arrow touching a non-public
 * node, enforcing inherited-visibility closure).
 */
export function buildPublicExport(fieldState = {}, localOverlay = {}) {
  const nodes = Array.isArray(fieldState?.nodes) ? fieldState.nodes : []
  const arrows = Array.isArray(fieldState?.arrows) ? fieldState.arrows : []
  const authorPubkey = fieldState?.author_pubkey || GENESIS_CURATOR_PUBKEY
  const overlayVis = localOverlay?.visibilityByNode || {}
  const overlayMeta = localOverlay?.metaByNode || {}
  const overlayArrowStatus = localOverlay?.statusByArrow || {}

  const nodesById = new Map(nodes.map((n) => [n.id, n]))

  function effectiveVisibility(node, visited = new Set()) {
    if (!node || typeof node.id !== 'string') return 'vault_only'
    if (visited.has(node.id)) return 'vault_only'
    visited.add(node.id)
    const own = overlayVis[node.id] || node.visibility || 'staged'
    if (own !== 'public') return own
    if (node.parent_id && nodesById.has(node.parent_id)) {
      const parentVis = effectiveVisibility(nodesById.get(node.parent_id), visited)
      if (parentVis !== 'public') return parentVis
    }
    return 'public'
  }

  const publicNodeIds = new Set()
  const records = []

  for (const node of nodes) {
    if (effectiveVisibility(node) !== 'public') continue
    const baseMeta = safeParseMeta(node.meta_json ?? node.meta)
    const extraMeta = overlayMeta[node.id] || {}
    const mergedMeta = { ...baseMeta, ...extraMeta }
    if (mergedMeta.ui_state === 'pruned') continue

    // Strip mutable local UI state (`ui_state`) from wire `meta` per PROTOCOL.md §3.3 & §3.5.
    const wireMeta = { ...mergedMeta }
    delete wireMeta.ui_state

    const unsignedNode = {
      v: 1,
      record: 'node',
      kind: node.kind || 'block',
      author_pubkey: node.author_pubkey || authorPubkey,
      author_role: node.author_role || 'human',
      parent_id: node.parent_id && publicNodeIds.has(node.parent_id) ? node.parent_id : null,
      span: node.span ?? null,
      content: node.content || '',
      meta: wireMeta,
      created_at: Number(node.created_at) || Date.now(),
    }
    const wireId = node.wire_id || domainContentId('stet.node.v1', unsignedNode)
    publicNodeIds.add(node.id)
    records.push({
      id: wireId,
      local_id: node.id,
      ...unsignedNode,
      sig: node.sig || null,
    })
  }

  for (const arrow of arrows) {
    if (!publicNodeIds.has(arrow.source_id) || !publicNodeIds.has(arrow.target_id)) continue
    const status = overlayArrowStatus[arrow.id] || arrow.status || 'proposed'
    if (status === 'pruned') continue
    const arrowMeta = safeParseMeta(arrow.meta_json ?? arrow.meta)
    const unsignedArrow = {
      v: 1,
      record: 'arrow',
      source_id: arrow.source_id,
      target_id: arrow.target_id,
      role: arrow.role,
      type: arrow.type || arrow.arrow_type,
      author_pubkey: arrow.author_pubkey || authorPubkey,
      valid_from: Number(arrow.valid_from || arrow.created_at) || Date.now(),
      meta: arrowMeta,
      created_at: Number(arrow.created_at) || Date.now(),
    }
    const wireId = arrow.wire_id || domainContentId('stet.arrow.v1', unsignedArrow)
    records.push({
      id: wireId,
      ...unsignedArrow,
      sig: arrow.sig || null,
    })
  }

  const jsonl = records.map((rec) => canonicalizeJcs(rec)).join('\n') + (records.length ? '\n' : '')

  // Build Living Credo Markdown summary.
  const census = computeCensusStateFromField(fieldState, localOverlay)
  const publicCensusAnswers = census.prompts.filter(
    (p) => p.answered && p.response && p.response.visibility === 'public',
  )
  const mdLines = [
    '# Living Credo',
    '',
    `- **Author Pubkey:** \`${authorPubkey}\``,
    `- **Protocol:** \`stet-core/v1\` · \`${GENESIS_CENSUS_TITLE}\``,
    `- **Public Records:** ${records.length} (${publicNodeIds.size} public nodes)`,
    '',
    '> *"Here are my foundations, votes, and open tensions — fork or contradict any node."*',
    '',
  ]

  if (publicCensusAnswers.length > 0) {
    for (const tier of [1, 2]) {
      const tierItems = publicCensusAnswers.filter((p) => p.tier === tier)
      if (tierItems.length === 0) continue
      mdLines.push(`## Tier ${tier}: ${tierItems[0].tierLabel}`, '')
      for (const item of tierItems) {
        const provenance = item.response.traced ? 'traced' : 'signed'
        const modeLabel = item.response.mode.toUpperCase()
        mdLines.push(`### ${item.order}. ${item.prompt}`)
        mdLines.push(`- **Mode:** \`${modeLabel}\` · **Provenance:** \`${provenance}\` · **Prompt ID:** \`${item.id.slice(0, 16)}…\``)
        mdLines.push('', item.response.content, '')
      }
    }
  } else if (publicNodeIds.size > 0) {
    mdLines.push('## Public Claims', '')
    for (const rec of records.filter((r) => r.record === 'node')) {
      const provenance = rec.meta?.trace?.schema === 'stet.trace.v1' ? 'traced' : 'signed'
      mdLines.push(`- **[${provenance}]** ${rec.content}`)
    }
    mdLines.push('')
  } else {
    mdLines.push('_No nodes are marked `public` yet. Flip Tier 1–2 Census answers or Field blocks from `staged` to `public` to publish your Living Credo._', '')
  }

  return {
    author_pubkey: authorPubkey,
    record_count: records.length,
    public_node_count: publicNodeIds.size,
    records,
    jsonl,
    markdown: mdLines.join('\n'),
  }
}

/**
 * Parse an untrusted peer `.stet.jsonl` stream under `<slice_context trust="untrusted_peer">`
 * and compute exact overlap, contradictions, forks, and unshared prompts against local state.
 */
export function diffPeerCredo({ localFieldState, localOverlay = {}, peerJsonl = '' } = {}) {
  const lines = String(peerJsonl ?? '')
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)

  const peerNodes = []
  const peerArrows = []
  const malformedLines = []
  let peerPubkey = null

  for (let i = 0; i < lines.length; i += 1) {
    try {
      const obj = JSON.parse(lines[i])
      if (!obj || typeof obj !== 'object' || Array.isArray(obj)) {
        malformedLines.push(i + 1)
        continue
      }
      if (!peerPubkey && typeof obj.author_pubkey === 'string') {
        peerPubkey = obj.author_pubkey
      }
      if (obj.record === 'node') peerNodes.push(obj)
      else if (obj.record === 'arrow') peerArrows.push(obj)
    } catch {
      malformedLines.push(i + 1)
    }
  }

  const localCensus = computeCensusStateFromField(localFieldState, localOverlay)
  const promptById = new Map(GENESIS_CENSUS_PROMPTS.map((p) => [p.id, p]))
  const promptBySlug = new Map(GENESIS_CENSUS_PROMPTS.map((p) => [p.slug, p]))

  const peerBySlug = new Map()
  for (const node of peerNodes) {
    const meta = safeParseMeta(node.meta ?? node.meta_json)
    let prompt = null
    if (typeof meta.census_prompt_id === 'string' && promptById.has(meta.census_prompt_id)) {
      prompt = promptById.get(meta.census_prompt_id)
    } else if (typeof meta.census_slug === 'string' && promptBySlug.has(meta.census_slug)) {
      prompt = promptBySlug.get(meta.census_slug)
    } else if (typeof node.parent_id === 'string' && promptById.has(node.parent_id)) {
      prompt = promptById.get(node.parent_id)
    }
    // Never allow an untrusted peer slice to match or probe Tier 3 `vault_only` prompts unless public.
    if (prompt && prompt.defaultVisibility !== 'vault_only') {
      peerBySlug.set(prompt.slug, {
        node_id: node.id || null,
        mode: meta.census_mode || 'state',
        stance: meta.census_stance || null,
        option_id: meta.census_option_id || null,
        content: String(node.content ?? ''),
        traced: Boolean(meta.trace && meta.trace.schema === 'stet.trace.v1'),
      })
    }
  }

  const agreements = []
  const tensions = []
  const forks = []
  const peerOnly = []

  for (const prompt of localCensus.prompts) {
    if (prompt.tier === 3) continue // Tier 3 stays strictly vault_only in local comparison
    const mine = prompt.response
    const theirs = peerBySlug.get(prompt.slug)
    if (!theirs) continue
    if (!mine) {
      peerOnly.push({
        prompt_id: prompt.id,
        slug: prompt.slug,
        prompt: prompt.prompt,
        peer: theirs,
      })
      continue
    }

    const entry = {
      prompt_id: prompt.id,
      slug: prompt.slug,
      prompt: prompt.prompt,
      local: {
        mode: mine.mode,
        stance: mine.stance,
        option_id: mine.option_id,
        content: mine.content,
        traced: mine.traced,
      },
      peer: theirs,
    }

    if (mine.mode === 'fork' || theirs.mode === 'fork') {
      forks.push(entry)
    } else if (
      mine.option_id &&
      theirs.option_id &&
      mine.option_id === theirs.option_id &&
      (mine.stance || 'prefers') === (theirs.stance || 'prefers')
    ) {
      agreements.push(entry)
    } else if (
      (mine.option_id && theirs.option_id && (mine.option_id !== theirs.option_id || mine.stance !== theirs.stance)) ||
      mine.content.trim().toLowerCase() !== theirs.content.trim().toLowerCase()
    ) {
      tensions.push(entry)
    } else {
      agreements.push(entry)
    }
  }

  return {
    trust_boundary: '<slice_context trust="untrusted_peer">',
    peer_pubkey: peerPubkey,
    peer_node_count: peerNodes.length,
    peer_arrow_count: peerArrows.length,
    malformed_lines: malformedLines,
    shared_prompt_count: agreements.length + tensions.length + forks.length,
    agreements,
    tensions,
    forks,
    peer_only: peerOnly,
  }
}
