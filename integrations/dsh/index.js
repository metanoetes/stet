// dsh-stet — Stet's revision trace as DeepSeek Harness tools.
//
// Stet is the instrument: it records every insert, delete, split, paste, pause and AI proposal, and it keeps those
// rows behind a single encrypted database on the author's machine. This module does not touch that database. It
// reads the trace Stet exports (`stet.trace/1`) and hands the agent three kinds of context it cannot get from a
// flat snapshot: what the author deleted, where they got stuck, and what they already refused.
//
// Authorship rule the tools exist to respect: the agent never writes the document. Anything it wants changed is a
// margin proposal the author accepts, and `stet_proposals` is where the author's verdicts are read back.

import Schema from '@deepseek-ai/schemastery'
import { defineTool } from '@deepseek-ai/dsh-tools'

import {
  loadTrace,
  renderBursts,
  renderDocument,
  renderLineage,
  renderProposals,
  renderTaste,
  resolveTracePath,
  summarize,
  traceFileInfo,
} from './lib/trace.js'

export const name = 'stet'

/** Without the tool registry there is nothing to register into. */
export const inject = ['tools']

export const Config = Schema.object({
  tracePath: Schema.string().default(''),
  maxChars: Schema.number().default(24000),
})

/** Every tool returns readable markdown for the model plus the same facts as structured data for programs. */
const text = (_args, value) => [{ type: 'text', text: value.markdown }]

const output = {
  schema: {
    type: 'object',
    additionalProperties: true,
    description: 'Reader-facing markdown plus the same facts as structured data.',
  },
  render: text,
}

export function apply(ctx, config) {
  const tracePath = () => resolveTracePath(config)
  const read = async () => (await loadTrace(tracePath())).trace

  ctx.tools.register(
    defineTool({
      name: 'stet_status',
      description:
        "Stet: whether the author's writing trace is available, and what it contains. Call this first — it says " +
        'which document the trace is for and how much history there is (paragraphs, friction bursts, semantic ' +
        'lineages, margin proposals, taste profile). Cheap; does not return prose.',
      parameters: {},
      output,
      async execute() {
        const path = tracePath()
        const info = await traceFileInfo(path)
        if (!info.exists) {
          return {
            markdown:
              `No Stet trace at \`${path}\`.\n\n` +
              'Stet exports one with **Settings → Export trace for the harness** (or point `tracePath` / `STET_TRACE` ' +
              'at an exported file). Until then Stet has nothing to offer this session.',
            data: { available: false, ...info },
          }
        }
        const trace = await read()
        const summary = summarize(trace)
        const ageS = Math.max(0, Math.round((Date.now() - info.modified_ms) / 1000))
        const markdown = [
          `**Stet trace** · ${summary.title || '(untitled)'} · doc \`${summary.doc_id ?? '?'}\``,
          `exported ${info.modified_ms ? `${ageS}s ago (${new Date(info.modified_ms).toISOString()})` : 'unknown'}, ${info.bytes} bytes, ${path}`,
          '',
          `- paragraphs: ${summary.paragraphs} (${summary.alive_paragraphs} alive, ${summary.paragraphs - summary.alive_paragraphs} deleted or merged)`,
          `- bursts: ${summary.bursts} (${summary.high_friction_bursts} high-friction)`,
          `- semantic lineages: ${summary.lineages}`,
          `- margin proposals: ${summary.proposals} (${summary.pending_proposals} pending)`,
          `- taste profile: ${summary.taste_traits} traits, ${summary.author_rules} author rules`,
          '',
          'The trace is a snapshot taken at export time. Deleted text, friction and refusals are the point: read ' +
            'them before proposing anything.',
        ].join('\n')
        return { markdown, data: { available: true, ...info, summary } }
      },
    }),
  )

  ctx.tools.register(
    defineTool({
      name: 'stet_document',
      description:
        "Stet: the author's current draft with paragraph anchors (`n_…`) and a compact history tag per paragraph " +
        '(bursts, high-friction counts, chars deleted/inserted, lineages). Anchors are what every other Stet tool ' +
        'takes. Optionally narrow to one paragraph and its neighbours.',
      parameters: {
        nodeId: { type: 'string', description: 'Paragraph anchor to narrow to, e.g. n_8a2f. Omit for the whole draft.' },
      },
      output,
      async execute(args) {
        const trace = await read()
        const markdown = renderDocument(trace, { nodeId: args.nodeId, maxChars: config.maxChars })
        const rows = args.nodeId ? trace.paragraphs.filter((p) => p.node_id === args.nodeId) : trace.paragraphs
        return { markdown, data: { doc: trace.doc, paragraphs: rows } }
      },
    }),
  )

  ctx.tools.register(
    defineTool({
      name: 'stet_lineage',
      description:
        "Stet: semantic lineage — what a paragraph used to say and what it became, with the inferred intent and " +
        'whether an AI suggestion was involved, accepted, modified or rejected. This is how the agent learns the ' +
        'author\'s direction without asking. Newest first.',
      parameters: {
        nodeId: { type: 'string', description: 'Paragraph anchor. Omit for the whole document.' },
        limit: { type: 'number', description: 'Maximum lineage rows (default 40).' },
      },
      output,
      async execute(args) {
        const trace = await read()
        const rows = args.limit ? { ...args, limit: args.limit } : args
        const markdown = renderLineage(trace, rows)
        return { markdown, data: { lineages: args.nodeId ? trace.lineages.filter((l) => l.node_id === args.nodeId) : trace.lineages } }
      },
    }),
  )

  ctx.tools.register(
    defineTool({
      name: 'stet_bursts',
      description:
        'Stet: Layer 2 friction. Each burst is a group of edits closed by a pause, a paragraph jump, Enter, a ' +
        'paste, a big delete or a proposal resolution, with chars in/out, del:ins ratio, rewrite count and stall ' +
        'time. High-friction bursts mark where the author was stuck or tearing something up — the best place to ' +
        'intervene, and the best place to stay quiet.',
      parameters: {
        nodeId: { type: 'string', description: 'Paragraph anchor. Omit for the whole document.' },
        highFrictionOnly: { type: 'boolean', description: 'Default true. False lists every burst.' },
        limit: { type: 'number', description: 'Maximum bursts (default 25).' },
      },
      output,
      async execute(args) {
        const trace = await read()
        const markdown = renderBursts(trace, {
          nodeId: args.nodeId,
          highFrictionOnly: args.highFrictionOnly !== false,
          limit: args.limit ?? 25,
        })
        return { markdown, data: { bursts: trace.bursts } }
      },
    }),
  )

  ctx.tools.register(
    defineTool({
      name: 'stet_taste',
      description:
        "Stet: the Author Taste Profile — what this author keeps doing, what they muted, and their binding rules. " +
        'Treat every rule and muted trait as a negative constraint: violating one is worse than saying nothing.',
      parameters: {},
      output,
      async execute() {
        const trace = await read()
        return { markdown: renderTaste(trace), data: { taste: trace.taste } }
      },
    }),
  )

  ctx.tools.register(
    defineTool({
      name: 'stet_proposals',
      description:
        'Stet: the margin — AI proposals already made, and the author\'s verdict on each. An accepted or modified ' +
        'proposal shows what the author actually chose; a dismissal is a refusal to repeat. Read this before ' +
        'proposing, so nothing is proposed twice.',
      parameters: {
        nodeId: { type: 'string', description: 'Paragraph anchor. Omit for the whole document.' },
        pendingOnly: { type: 'boolean', description: 'Only unresolved proposals.' },
        limit: { type: 'number', description: 'Maximum proposals (default 20).' },
      },
      output,
      async execute(args) {
        const trace = await read()
        const markdown = renderProposals(trace, {
          nodeId: args.nodeId,
          pendingOnly: args.pendingOnly === true,
          limit: args.limit ?? 20,
        })
        return { markdown, data: { proposals: trace.proposals } }
      },
    }),
  )
}
