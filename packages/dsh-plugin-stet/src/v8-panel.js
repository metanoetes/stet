// The v8 Field workspace (`/api/stet-v8`): a 3-mode interactive local protocol head:
//   1. Field          — collapsible thread, `signed` vs `traced` provenance badges, visibility
//                       controls, standing attestations (Canonize / Prune), and Quick v8 Composer
//   2. Genesis Census — 30-prompt 3-tier onboarding with Vote, State, and Fork response speeds
//   3. Credo & Sync   — render portable Living Credo (Markdown / .stet.jsonl) & import/diff peer slices

import {
  buildFieldThread,
  CENSUS_TIERS,
  groupArrowsByStanding,
  liveDraftBlocks,
  NODE_VISIBILITIES,
  nodeTitle,
  nodeUiState,
  normalizeCensusDiff,
  normalizeCensusState,
  normalizeFieldState,
  parseArrowMeta,
  parseTraceProvenance,
  readerNodeBody,
  summarizeCensusProgress,
} from './v8-field.js'

const FIELD_API = '/api/stet-v8'

async function defaultCallFieldHost(method, params = {}) {
  if (typeof fetch !== 'function') throw new Error('fetch is unavailable')
  const response = await fetch(FIELD_API, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
    credentials: 'same-origin',
    body: JSON.stringify({ method, params }),
  })
  let payload = null
  try { payload = await response.json() } catch { payload = null }
  if (!response.ok) {
    throw new Error(`Stet v8 host answered HTTP ${response.status}`)
  }
  if (!payload || payload.ok !== true) {
    const error = payload && payload.error ? payload.error : {}
    const failure = new Error(error.message || 'The Stet v8 host refused the request.')
    failure.code = error.code
    throw failure
  }
  return payload.value
}

const FIELD_CSS = `
.stet-v8-shell { max-width: 940px; margin: 0 auto; padding: 26px 24px 68px; color: var(--dsh-text, #1f2328); font-size: 14px; }
.stet-v8-head { display: flex; flex-wrap: wrap; align-items: center; gap: 10px; margin-bottom: 14px; }
.stet-v8-title { font-size: 22px; font-weight: 650; margin: 0 10px 0 0; }
.stet-v8-sub { opacity: .68; font-size: 12px; margin-right: auto; }
.stet-v8-tabs { display: flex; flex-wrap: wrap; gap: 6px; border-bottom: 1px solid var(--dsh-border, #d0d5d9); padding-bottom: 10px; margin-bottom: 18px; }
.stet-v8-tab { border: 1px solid var(--dsh-border, #c8cdd1); background: transparent; border-radius: 999px; padding: 5px 13px; cursor: pointer; color: inherit; font-size: 13px; font-weight: 500; }
.stet-v8-tab[aria-selected="true"] { background: var(--dsh-text, #1f2328); color: var(--dsh-bg, #ffffff); border-color: var(--dsh-text, #1f2328); }
.stet-v8-btn { border: 1px solid var(--dsh-border, #c8cdd1); background: transparent; border-radius: 6px; padding: 5px 10px; cursor: pointer; color: inherit; font-size: 12.5px; }
.stet-v8-btn-primary { background: var(--dsh-text, #1f2328); color: var(--dsh-bg, #ffffff); border-color: var(--dsh-text, #1f2328); font-weight: 550; }
.stet-v8-btn-sm { padding: 2px 8px; font-size: 11.5px; }
.stet-v8-btn:disabled { opacity: .48; cursor: default; }
.stet-v8-note { padding: 10px 13px; background: var(--dsh-surface, #f4f6f8); border-radius: 8px; margin-bottom: 14px; font-size: 13px; line-height: 1.45; }
.stet-v8-error { padding: 10px 12px; border-left: 3px solid #b42318; background: rgba(180, 35, 24, 0.06); border-radius: 4px; margin-bottom: 14px; font-size: 13px; }
.stet-v8-panel-card { border: 1px solid var(--dsh-border, #d0d5d9); border-radius: 8px; padding: 14px 16px; margin-bottom: 16px; }
.stet-v8-section-title { font-size: 15px; font-weight: 600; margin: 0 0 8px; }
.stet-v8-input, .stet-v8-textarea, .stet-v8-select { box-sizing: border-box; border: 1px solid var(--dsh-border, #c8cdd1); border-radius: 6px; background: transparent; color: inherit; font: inherit; padding: 7px 9px; }
.stet-v8-input, .stet-v8-textarea { width: 100%; }
.stet-v8-textarea { min-height: 74px; resize: vertical; line-height: 1.45; }
.stet-v8-select-sm { padding: 1px 6px; font-size: 11.5px; border-radius: 999px; }
.stet-v8-row { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
.stet-v8-card { border-left: 2px solid var(--dsh-border, #d0d5d9); padding: 2px 0 8px 12px; margin: 10px 0 10px 2px; }
.stet-v8-body { white-space: pre-wrap; line-height: 1.52; overflow-wrap: anywhere; margin: 4px 0 6px; }
.stet-v8-meta { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; font-size: 12px; opacity: .88; margin-bottom: 4px; }
.stet-v8-kicker { border: 1px solid var(--dsh-border, #c8cdd1); border-radius: 999px; padding: 1px 8px; font-size: 11.5px; }
.stet-v8-provenance[data-provenance-tier="traced"] { border-color: #1a7f37; color: #1a7f37; font-weight: 550; }
.stet-v8-vis-pill[data-visibility="vault_only"] { border-style: dashed; opacity: .85; }
.stet-v8-vis-pill[data-visibility="public"] { font-weight: 550; }
.stet-v8-pruned .stet-v8-body { display: none; }
.stet-v8-pruned .stet-v8-meta::after { content: ' pruned · stub'; opacity: .75; }
.stet-v8-kids { margin-left: 10px; }
.stet-v8-drafts { margin-top: 22px; border-top: 1px solid var(--dsh-border, #d0d5d9); padding-top: 12px; }
.stet-v8-draft { white-space: pre-wrap; margin: 6px 0; }
.stet-v8-progress-track { width: 100%; height: 7px; background: var(--dsh-surface, #e8ecef); border-radius: 999px; overflow: hidden; margin: 8px 0 12px; }
.stet-v8-progress-fill { height: 100%; background: var(--dsh-text, #1f2328); transition: width .18s ease; }
.stet-v8-prompt-card { border: 1px solid var(--dsh-border, #d0d5d9); border-radius: 8px; padding: 13px 15px; margin-bottom: 12px; }
.stet-v8-option { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px; padding: 6px 9px; border-radius: 6px; background: var(--dsh-surface, #f4f6f8); margin: 5px 0; font-size: 13px; }
.stet-v8-vote-active { font-weight: 650; border-color: currentColor; }
.stet-v8-diff-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(170px, 1fr)); gap: 10px; margin: 12px 0; }
.stet-v8-stat { padding: 10px 12px; border-radius: 8px; background: var(--dsh-surface, #f4f6f8); }
.stet-v8-stat-num { font-size: 20px; font-weight: 650; }
.stet-v8-stat-label { font-size: 11.5px; opacity: .76; }
`

function formatTraceTooltip(prov) {
  if (prov.tier !== 'traced') return 'Baseline BIP-340 Schnorr signed node'
  const secs = Math.round(prov.editSpanMs / 1000)
  const pastePct = Math.round(prov.pasteRatio * 100)
  const rootShort = prov.traceRootHash ? ` · root ${prov.traceRootHash.slice(0, 10)}…` : ''
  return `stet.trace.v1 · ${prov.burstCount} bursts · ${prov.revisionCount} revisions · ${secs}s span · ${pastePct}% paste${rootShort}`
}

function extractRenderedText(result) {
  if (typeof result === 'string') return result
  if (!result || typeof result !== 'object') return ''
  for (const key of ['content', 'credo', 'markdown', 'jsonl', 'text', 'output']) {
    if (typeof result[key] === 'string') return result[key]
  }
  if (Array.isArray(result.lines)) return result.lines.join('\n')
  return JSON.stringify(result, null, 2)
}

function describeDiffItem(item, index) {
  if (typeof item === 'string') return item
  if (!item || typeof item !== 'object') return `Item ${index + 1}`
  const promptLabel = item.prompt_title ?? item.prompt_content ?? item.prompt ?? item.prompt_id ?? `Prompt ${index + 1}`
  const ours = item.local_summary ?? item.local_content ?? item.local ?? item.ours ?? ''
  const theirs = item.peer_summary ?? item.peer_content ?? item.peer ?? item.theirs ?? ''
  const detail = item.summary ?? item.rationale ?? item.option_content ?? ''
  const parts = [String(promptLabel)]
  if (detail) parts.push(String(detail))
  if (ours || theirs) parts.push([ours ? `Local: ${ours}` : '', theirs ? `Peer: ${theirs}` : ''].filter(Boolean).join(' ↔ '))
  return parts.join(' — ')
}

export function createV8FieldPanel(React, panelOptions = {}) {
  const h = React.createElement
  const { useCallback, useEffect, useMemo, useState } = React
  const callHost = typeof panelOptions.callHost === 'function' ? panelOptions.callHost : defaultCallFieldHost

  function FieldNode({
    node,
    view,
    state,
    depth,
    collapsed,
    toggleCollapse,
    readerMode,
    busy,
    onChangeVisibility,
    onAttestStanding,
  }) {
    const children = view.childrenByParent.get(node.id) || []
    const merges = view.mergeParentsByNode.get(node.id) || []
    const backlinks = view.backlinksByNode.get(node.id) || []
    const isPruned = view.prunedIds.has(node.id)
    const isCollapsed = collapsed.has(node.id)
    const uiState = nodeUiState(node)
    const provenance = parseTraceProvenance(node)
    const visibility = typeof node.visibility === 'string' && node.visibility ? node.visibility : 'staged'
    const isLocalNode = !state?.author_pubkey || !node.author_pubkey || node.author_pubkey === state.author_pubkey
    const visibleBody = readerMode ? readerNodeBody(node, state, view.prunedIds) : node.content

    const provenanceLabel = provenance.tier === 'traced'
      ? `traced · ${provenance.burstCount} ${provenance.burstCount === 1 ? 'burst' : 'bursts'}`
      : 'signed'

    return h('div', { className: 'stet-v8-card' + (isPruned ? ' stet-v8-pruned' : ''), 'data-node-id': node.id },
      h('div', { className: 'stet-v8-meta' },
        children.length > 0
          ? h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btn-sm',
            'aria-expanded': isCollapsed ? 'false' : 'true',
            'aria-label': (isCollapsed ? 'Expand ' : 'Collapse ') + nodeTitle(node, 28),
            onClick: () => toggleCollapse(node.id),
          }, isCollapsed ? '[+]' : '[-]')
          : h('span', { 'aria-hidden': 'true' }, '•'),
        h('strong', null, nodeTitle(node, 72)),
        h('span', { className: 'stet-v8-kicker' }, node.kind || 'block'),
        node.author_role ? h('span', { className: 'stet-v8-kicker' }, node.author_role) : null,
        h('span', {
          className: 'stet-v8-kicker stet-v8-provenance',
          'data-provenance-tier': provenance.tier,
          title: formatTraceTooltip(provenance),
        }, provenanceLabel),
        !readerMode && isLocalNode
          ? h('select', {
            className: 'stet-v8-select stet-v8-select-sm',
            'data-v8-visibility': node.id,
            'aria-label': `Visibility for ${nodeTitle(node, 28)}`,
            value: NODE_VISIBILITIES.includes(visibility) ? visibility : 'staged',
            disabled: busy,
            onChange: (event) => onChangeVisibility(node.id, event.target.value),
          }, NODE_VISIBILITIES.map((vis) => h('option', { key: vis, value: vis }, vis)))
          : h('span', {
            className: 'stet-v8-kicker stet-v8-vis-pill',
            'data-visibility': visibility,
          }, visibility),
        uiState ? h('span', { className: 'stet-v8-kicker' }, uiState) : null,
        merges.length > 0 ? h('span', { className: 'stet-v8-kicker' }, `merge of ${merges.length}`) : null,
        ...backlinks.slice(0, 6).map((link) => {
          const standing = link.arrow.standing ?? link.arrow.status ?? 'canon'
          return h('span', {
            key: link.arrow.id,
            className: 'stet-v8-kicker',
            title: `${link.arrow.id} (${standing})`,
          }, `${link.direction === 'out' ? '↗' : '↙'} ${link.type}${standing === 'proposed' ? ' · proposed' : ''}`)
        }),
        !readerMode
          ? h('span', { className: 'stet-v8-row' },
            (isPruned || uiState === 'proposed' || node.standing === 'proposed')
              ? h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btn-sm',
                'data-v8-node-canon': node.id,
                disabled: busy,
                onClick: () => onAttestStanding(node.id, 'canon'),
              }, 'Canonize')
              : null,
            !isPruned
              ? h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btn-sm',
                'data-v8-node-prune': node.id,
                disabled: busy,
                onClick: () => onAttestStanding(node.id, 'pruned'),
              }, 'Prune')
              : null)
          : null,
      ),
      isCollapsed ? null : [
        h('div', { className: 'stet-v8-body', key: 'body' }, visibleBody),
        children.length > 0 ? h('div', { className: 'stet-v8-kids', key: 'kids' },
          children.map((childId) => {
            const child = view.nodesById.get(childId)
            return child
              ? h(FieldNode, {
                key: child.id,
                node: child,
                view,
                state,
                depth: depth + 1,
                collapsed,
                toggleCollapse,
                readerMode,
                busy,
                onChangeVisibility,
                onAttestStanding,
              })
              : null
          })) : null,
      ],
    )
  }

  function CensusPromptCard({ prompt, busy, onVote, onSubmitText }) {
    const [mode, setMode] = useState('state')
    const [draft, setDraft] = useState('')
    const [visibility, setVisibility] = useState(prompt.defaultVisibility)

    const tierMeta = CENSUS_TIERS.find((t) => t.tier === prompt.tier) || CENSUS_TIERS[0]
    const handleSubmit = async () => {
      const trimmed = draft.trim()
      if (!trimmed) return
      const ok = await onSubmitText({
        prompt_id: prompt.id,
        mode,
        content: trimmed,
        visibility,
      })
      if (ok) setDraft('')
    }

    return h('article', { className: 'stet-v8-prompt-card', 'data-census-prompt': prompt.id },
      h('div', { className: 'stet-v8-meta' },
        h('span', { className: 'stet-v8-kicker' }, `#${prompt.index}`),
        h('span', {
          className: 'stet-v8-kicker stet-v8-vis-pill',
          'data-visibility': prompt.defaultVisibility,
        }, tierMeta.shortLabel),
        h('span', { className: 'stet-v8-kicker' }, prompt.answered ? 'Answered' : 'Open'),
      ),
      h('p', { style: { fontWeight: 600, margin: '6px 0 10px', lineHeight: 1.45 } }, prompt.content || `Prompt ${prompt.id}`),
      prompt.options.length > 0
        ? h('div', { 'data-census-options': prompt.id, style: { marginBottom: '10px' } },
          prompt.options.map((opt) => h('div', { key: opt.id, className: 'stet-v8-option' },
            h('span', null, opt.content || opt.id),
            h('div', { className: 'stet-v8-row' },
              h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btn-sm' + (opt.preference === 'prefers' ? ' stet-v8-vote-active' : ''),
                'data-census-vote-prefer': opt.id,
                'aria-pressed': opt.preference === 'prefers' ? 'true' : 'false',
                disabled: busy,
                onClick: () => onVote(prompt.id, opt.id, 'prefers'),
              }, 'Prefer'),
              h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btn-sm' + (opt.preference === 'rejects' ? ' stet-v8-vote-active' : ''),
                'data-census-vote-reject': opt.id,
                'aria-pressed': opt.preference === 'rejects' ? 'true' : 'false',
                disabled: busy,
                onClick: () => onVote(prompt.id, opt.id, 'rejects'),
              }, 'Reject')))))
        : null,
      prompt.answers.length > 0
        ? h('div', { style: { marginBottom: '10px' } },
          prompt.answers.map((ans) => h('div', { key: ans.id, className: 'stet-v8-note', style: { marginBottom: '6px' } },
            h('div', { className: 'stet-v8-meta' },
              h('span', { className: 'stet-v8-kicker' }, ans.mode === 'fork' ? 'forked premise' : 'statement'),
              h('span', { className: 'stet-v8-kicker' }, ans.visibility)),
            h('div', { className: 'stet-v8-body' }, ans.content))))
        : null,
      h('div', { style: { marginTop: '8px' } },
        h('div', { className: 'stet-v8-row', style: { marginBottom: '6px' } },
          h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btn-sm' + (mode === 'state' ? ' stet-v8-btn-primary' : ''),
            'data-census-mode-state': prompt.id,
            'aria-pressed': mode === 'state' ? 'true' : 'false',
            onClick: () => setMode('state'),
          }, 'State'),
          h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btn-sm' + (mode === 'fork' ? ' stet-v8-btn-primary' : ''),
            'data-census-mode-fork': prompt.id,
            'aria-pressed': mode === 'fork' ? 'true' : 'false',
            onClick: () => setMode('fork'),
          }, 'Fork / Reframe Premise'),
          h('label', { style: { marginLeft: 'auto', fontSize: '12px' } },
            'Visibility: ',
            h('select', {
              className: 'stet-v8-select stet-v8-select-sm',
              'data-census-visibility': prompt.id,
              value: visibility,
              disabled: busy,
              onChange: (event) => setVisibility(event.target.value),
            }, NODE_VISIBILITIES.map((vis) => h('option', { key: vis, value: vis }, vis)))),
        ),
        h('textarea', {
          className: 'stet-v8-textarea',
          'data-census-input': prompt.id,
          'aria-label': mode === 'fork' ? `Fork or reframe ${prompt.id}` : `Statement for ${prompt.id}`,
          placeholder: mode === 'fork'
            ? 'Split a false dichotomy or reframe the premise of this prompt…'
            : 'Write your concise statement on this prompt…',
          value: draft,
          onChange: (event) => setDraft(event.target.value),
        }),
        h('div', { className: 'stet-v8-row', style: { marginTop: '6px', justifyContent: 'flex-end' } },
          h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btn-primary',
            'data-census-submit': prompt.id,
            disabled: busy || draft.trim().length === 0,
            onClick: () => { void handleSubmit() },
          }, mode === 'fork' ? 'Submit Fork' : 'Submit Statement')),
      ),
    )
  }

  return function V8FieldPage() {
    const [activeTab, setActiveTab] = useState('field')
    const [state, setState] = useState(null)
    const [error, setError] = useState(null)
    const [notice, setNotice] = useState(null)
    const [loading, setLoading] = useState(true)
    const [busy, setBusy] = useState(false)
    const [readerMode, setReaderMode] = useState(false)
    const [collapsed, setCollapsed] = useState(() => new Set())

    // Quick v8 Composer state
    const [composeDocTarget, setComposeDocTarget] = useState('__new__')
    const [composeTitle, setComposeTitle] = useState('')
    const [composeBody, setComposeBody] = useState('')

    // Genesis Census state
    const [censusRaw, setCensusRaw] = useState(null)
    const [censusLoading, setCensusLoading] = useState(false)
    const [tierFilter, setTierFilter] = useState(0)

    // Credo & Sync state
    const [credoFormat, setCredoFormat] = useState('markdown')
    const [includeStaged, setIncludeStaged] = useState(true)
    const [credoOutput, setCredoOutput] = useState('')
    const [peerJsonl, setPeerJsonl] = useState('')
    const [diffResult, setDiffResult] = useState(null)
    const [importResult, setImportResult] = useState(null)

    const refresh = useCallback(async () => {
      setLoading(true)
      try {
        const raw = await callHost('field_state', {})
        setState(normalizeFieldState(raw))
        setError(null)
      } catch (err) {
        setError(err && err.message ? err.message : String(err))
      } finally {
        setLoading(false)
      }
    }, [])

    const loadCensus = useCallback(async () => {
      setCensusLoading(true)
      try {
        const raw = await callHost('census_state', {})
        setCensusRaw(raw)
        setError(null)
      } catch (err) {
        setError(err && err.message ? err.message : String(err))
      } finally {
        setCensusLoading(false)
      }
    }, [])

    useEffect(() => { void refresh() }, [refresh])
    useEffect(() => {
      if (activeTab === 'census' && censusRaw === null && !censusLoading) {
        void loadCensus()
      }
    }, [activeTab, censusRaw, censusLoading, loadCensus])

    const view = useMemo(() => (state ? buildFieldThread(state) : null), [state])
    const drafts = useMemo(() => (state ? liveDraftBlocks(state) : []), [state])
    const arrowGroups = useMemo(() => groupArrowsByStanding(state?.arrows || []), [state])
    const census = useMemo(() => normalizeCensusState(censusRaw), [censusRaw])
    const censusProgress = useMemo(() => summarizeCensusProgress(censusRaw), [censusRaw])
    const normalizedDiff = useMemo(() => (diffResult ? normalizeCensusDiff(diffResult) : null), [diffResult])

    const toggleCollapse = useCallback((id) => {
      setCollapsed((previous) => {
        const next = new Set(previous)
        if (next.has(id)) next.delete(id)
        else next.add(id)
        return next
      })
    }, [])

    const runMutation = useCallback(async (fn) => {
      setBusy(true)
      setError(null)
      try {
        return await fn()
      } catch (err) {
        setError(err && err.message ? err.message : String(err))
        return null
      } finally {
        setBusy(false)
      }
    }, [])

    const handleChangeVisibility = useCallback(async (nodeId, visibility) => {
      await runMutation(async () => {
        await callHost('set_node_visibility', { node_id: nodeId, visibility })
        await refresh()
      })
    }, [runMutation, refresh])

    const handleAttestStanding = useCallback(async (targetId, standing) => {
      await runMutation(async () => {
        await callHost('attest_standing', { target_id: targetId, standing })
        await refresh()
      })
    }, [runMutation, refresh])

    const handleCompose = useCallback(async (settleNow) => {
      const bodyText = composeBody.trim()
      const titleText = composeTitle.trim()
      if (!bodyText && !titleText) return
      await runMutation(async () => {
        let docId = composeDocTarget
        if (docId === '__new__') {
          const opening = titleText || nodeTitle({ content: bodyText }, 72)
          const created = await callHost('create_document', { text: opening })
          docId = created && typeof created.id === 'string' ? created.id : created?.doc_id
          if (!docId) throw new Error('create_document did not return a document id')
        }
        const blockContent = bodyText || titleText
        const blockId = `b_${Date.now().toString(36)}`
        await callHost('upsert_live_projection', {
          doc_id: docId,
          block_id: blockId,
          content: blockContent,
        })
        if (settleNow) {
          await callHost('settle_live_projections', {
            doc_id: docId,
            block_ids: [blockId],
          })
          setNotice('Settled new immutable block into the v8 Field.')
        } else {
          setNotice('Saved block to live scratchpad.')
        }
        setComposeTitle('')
        setComposeBody('')
        await refresh()
      })
    }, [composeBody, composeTitle, composeDocTarget, runMutation, refresh])

    const handleSettleDraft = useCallback(async (docId, blockId) => {
      await runMutation(async () => {
        await callHost('settle_live_projections', { doc_id: docId, block_ids: [blockId] })
        await refresh()
      })
    }, [runMutation, refresh])

    const handleDiscardDraft = useCallback(async (docId, blockId) => {
      await runMutation(async () => {
        await callHost('delete_live_projection', { doc_id: docId, block_id: blockId })
        await refresh()
      })
    }, [runMutation, refresh])

    const handleSeedCensus = useCallback(async () => {
      await runMutation(async () => {
        await callHost('seed_census', {})
        await Promise.all([loadCensus(), refresh()])
      })
    }, [runMutation, loadCensus, refresh])

    const handleCensusVote = useCallback(async (promptId, targetOptionId, preference) => {
      await runMutation(async () => {
        await callHost('answer_census', {
          prompt_id: promptId,
          mode: 'vote',
          target_option_id: targetOptionId,
          preference,
        })
        await Promise.all([loadCensus(), refresh()])
      })
    }, [runMutation, loadCensus, refresh])

    const handleCensusTextAnswer = useCallback(async (payload) => {
      const res = await runMutation(async () => {
        await callHost('answer_census', payload)
        await Promise.all([loadCensus(), refresh()])
        return true
      })
      return res === true
    }, [runMutation, loadCensus, refresh])

    const handleRenderCredo = useCallback(async () => {
      await runMutation(async () => {
        const result = await callHost('render_credo', {
          format: credoFormat,
          include_staged: includeStaged,
        })
        setCredoOutput(extractRenderedText(result))
      })
    }, [credoFormat, includeStaged, runMutation])

    const handleExportJsonl = useCallback(async () => {
      await runMutation(async () => {
        const result = await callHost('export_jsonl', {})
        setCredoFormat('jsonl')
        setCredoOutput(extractRenderedText(result))
      })
    }, [runMutation])

    const callPeerJsonlRpc = useCallback(async (method, rawStream) => {
      try {
        return await callHost(method, { jsonl: rawStream })
      } catch (err) {
        if (err && err.code === 'invalid_params' && /peer_jsonl/i.test(String(err.message))) {
          return await callHost(method, { peer_jsonl: rawStream })
        }
        throw err
      }
    }, [])

    const handleDiffCensus = useCallback(async () => {
      const trimmed = peerJsonl.trim()
      if (!trimmed) return
      await runMutation(async () => {
        const res = await callPeerJsonlRpc('diff_census', trimmed)
        setDiffResult(res)
      })
    }, [peerJsonl, runMutation, callPeerJsonlRpc])

    const handleImportPeer = useCallback(async () => {
      const trimmed = peerJsonl.trim()
      if (!trimmed) return
      await runMutation(async () => {
        const res = await callPeerJsonlRpc('import_peer_jsonl', trimmed)
        setImportResult(res || { imported: true })
        await refresh()
      })
    }, [peerJsonl, runMutation, callPeerJsonlRpc, refresh])

    const handleCopyCredo = useCallback(async () => {
      if (!credoOutput) return
      try {
        if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
          await navigator.clipboard.writeText(credoOutput)
          setNotice('Copied Living Credo to clipboard.')
        }
      } catch {
        // Ignore clipboard errors in headless environments.
      }
    }, [credoOutput])

    if (loading && !state) {
      return h('div', { className: 'stet-v8-shell' }, h('style', null, FIELD_CSS), 'Loading the v8 Field…')
    }

    const filteredPrompts = tierFilter === 0
      ? census.prompts
      : census.prompts.filter((p) => p.tier === tierFilter)

    const downloadHref = credoOutput
      ? `data:text/plain;charset=utf-8,${encodeURIComponent(credoOutput)}`
      : null
    const downloadName = credoFormat === 'jsonl' ? 'living-credo.stet.jsonl' : 'living-credo.md'

    return h('main', { className: 'stet-v8-shell', 'data-stet-v8-field': '' },
      h('style', null, FIELD_CSS),
      h('header', { className: 'stet-v8-head' },
        h('h1', { className: 'stet-v8-title' }, 'Stet Field'),
        h('span', { className: 'stet-v8-sub' }, 'v8 · immutable nodes, weighted arrows, signed & traced provenance'),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn',
          onClick: () => { void (activeTab === 'census' ? Promise.all([refresh(), loadCensus()]) : refresh()) },
          disabled: loading || censusLoading,
        }, loading || censusLoading ? 'Refreshing…' : 'Refresh'),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn',
          'aria-pressed': readerMode,
          onClick: () => setReaderMode((value) => !value),
        }, readerMode ? 'Reader Mode on' : 'Reader Mode'),
      ),
      h('nav', { className: 'stet-v8-tabs', role: 'tablist', 'aria-label': 'Stet v8 workspace' },
        h('button', {
          type: 'button',
          role: 'tab',
          className: 'stet-v8-tab',
          'data-v8-tab': 'field',
          'aria-selected': activeTab === 'field' ? 'true' : 'false',
          onClick: () => setActiveTab('field'),
        }, `Field${arrowGroups.proposed.length > 0 ? ` (${arrowGroups.proposed.length} proposed)` : ''}`),
        h('button', {
          type: 'button',
          role: 'tab',
          className: 'stet-v8-tab',
          'data-v8-tab': 'census',
          'aria-selected': activeTab === 'census' ? 'true' : 'false',
          onClick: () => setActiveTab('census'),
        }, censusRaw && censusProgress.totalPrompts > 0
          ? `Genesis Census (${censusProgress.answeredCount}/${censusProgress.totalPrompts})`
          : 'Genesis Census'),
        h('button', {
          type: 'button',
          role: 'tab',
          className: 'stet-v8-tab',
          'data-v8-tab': 'credo',
          'aria-selected': activeTab === 'credo' ? 'true' : 'false',
          onClick: () => setActiveTab('credo'),
        }, 'Credo & Sync'),
      ),
      error ? h('div', { className: 'stet-v8-error', role: 'alert' }, error) : null,
      notice ? h('div', { className: 'stet-v8-note' }, notice) : null,

      /* ----------------------------- TAB 1: FIELD ----------------------------- */
      activeTab === 'field' ? h('div', { 'data-v8-panel': 'field' },
        !readerMode ? h('section', { className: 'stet-v8-panel-card', 'data-v8-composer': '' },
          h('div', { className: 'stet-v8-row', style: { marginBottom: '8px' } },
            h('h2', { className: 'stet-v8-section-title', style: { margin: 0, marginRight: 'auto' } }, 'Quick v8 Composer'),
            h('label', { style: { fontSize: '12px' } },
              'Target: ',
              h('select', {
                className: 'stet-v8-select stet-v8-select-sm',
                'data-v8-compose-target': '',
                value: composeDocTarget,
                disabled: busy,
                onChange: (event) => setComposeDocTarget(event.target.value),
              },
                h('option', { value: '__new__' }, 'New document'),
                ...(view ? view.roots.map((rootNode) => h('option', { key: rootNode.id, value: rootNode.id }, nodeTitle(rootNode, 40))) : []))),
          ),
          composeDocTarget === '__new__'
            ? h('input', {
              type: 'text',
              className: 'stet-v8-input',
              'data-v8-compose-title': '',
              'aria-label': 'Document title or opening claim',
              placeholder: 'Document title or opening claim (optional)…',
              style: { marginBottom: '8px' },
              value: composeTitle,
              onChange: (event) => setComposeTitle(event.target.value),
            })
            : null,
          h('textarea', {
            className: 'stet-v8-textarea',
            'data-v8-compose-body': '',
            'aria-label': 'Block content',
            placeholder: 'Write a claim or block to settle into the v8 Field…',
            value: composeBody,
            onChange: (event) => setComposeBody(event.target.value),
          }),
          h('div', { className: 'stet-v8-row', style: { marginTop: '8px', justifyContent: 'flex-end' } },
            h('button', {
              type: 'button',
              className: 'stet-v8-btn',
              'data-v8-compose-draft': '',
              disabled: busy || (!composeBody.trim() && !composeTitle.trim()),
              onClick: () => { void handleCompose(false) },
            }, 'Save Live Draft'),
            h('button', {
              type: 'button',
              className: 'stet-v8-btn stet-v8-btn-primary',
              'data-v8-compose-settle': '',
              disabled: busy || (!composeBody.trim() && !composeTitle.trim()),
              onClick: () => { void handleCompose(true) },
            }, 'Compose & Settle')),
        ) : null,

        !readerMode && arrowGroups.proposed.length > 0 ? h('section', {
          className: 'stet-v8-panel-card',
          'data-v8-review-queue': '',
        },
          h('h2', { className: 'stet-v8-section-title' }, `Proposed Arrows (${arrowGroups.proposed.length})`),
          arrowGroups.proposed.map((arrow) => {
            const sourceNode = view?.nodesById.get(arrow.source_id)
            const targetNode = view?.nodesById.get(arrow.target_id)
            const arrowMeta = parseArrowMeta(arrow)
            const rationale = arrow.rationale || arrowMeta.rationale || ''
            return h('div', { key: arrow.id, className: 'stet-v8-option', 'data-proposed-arrow': arrow.id },
              h('div', null,
                h('strong', null, `${arrow.role}.${arrow.type}`),
                ' · ',
                sourceNode ? nodeTitle(sourceNode, 34) : arrow.source_id,
                ' → ',
                targetNode ? nodeTitle(targetNode, 34) : arrow.target_id,
                rationale ? h('div', { style: { fontSize: '12px', opacity: 0.78 } }, rationale) : null),
              h('div', { className: 'stet-v8-row' },
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btn-sm',
                  'data-v8-attest-canon': arrow.id,
                  disabled: busy,
                  onClick: () => { void handleAttestStanding(arrow.id, 'canon') },
                }, 'Canonize'),
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btn-sm',
                  'data-v8-attest-prune': arrow.id,
                  disabled: busy,
                  onClick: () => { void handleAttestStanding(arrow.id, 'pruned') },
                }, 'Prune')))
          })) : null,

        view && view.roots.length === 0
          ? h('p', null, 'No nodes yet. Compose a block above or start the Genesis Census.')
          : null,
        view ? h('div', { className: 'stet-v8-thread' },
          view.roots.map((node) => h(FieldNode, {
            key: node.id,
            node,
            view,
            state,
            depth: 0,
            collapsed,
            toggleCollapse,
            readerMode,
            busy,
            onChangeVisibility: handleChangeVisibility,
            onAttestStanding: handleAttestStanding,
          }))) : null,
        drafts.length > 0 ? h('section', { className: 'stet-v8-drafts' },
          h('h2', { className: 'stet-v8-section-title' }, 'Live drafts'),
          drafts.map((draft) => h('div', { key: `${draft.doc_id}:${draft.block_id}`, className: 'stet-v8-panel-card' },
            h('div', { className: 'stet-v8-meta' },
              h('span', null, `${draft.doc_id} · ${draft.block_id}`),
              !readerMode ? h('span', { className: 'stet-v8-row', style: { marginLeft: 'auto' } },
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btn-sm stet-v8-btn-primary',
                  'data-v8-draft-settle': `${draft.doc_id}:${draft.block_id}`,
                  disabled: busy,
                  onClick: () => { void handleSettleDraft(draft.doc_id, draft.block_id) },
                }, 'Settle'),
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btn-sm',
                  'data-v8-draft-discard': `${draft.doc_id}:${draft.block_id}`,
                  disabled: busy,
                  onClick: () => { void handleDiscardDraft(draft.doc_id, draft.block_id) },
                }, 'Discard')) : null),
            h('div', { className: 'stet-v8-draft' }, draft.content),
          ))) : null,
      ) : null,

      /* ------------------------- TAB 2: GENESIS CENSUS ------------------------ */
      activeTab === 'census' ? h('section', { 'data-v8-census': '' },
        h('div', { className: 'stet-v8-panel-card' },
          h('div', { className: 'stet-v8-row' },
            h('h2', { className: 'stet-v8-section-title', style: { margin: 0, marginRight: 'auto' } }, census.title),
            h('strong', { 'data-v8-census-progress': '' },
              `${censusProgress.answeredCount} / ${censusProgress.totalPrompts || 30} answered (${censusProgress.completionPercent}%)`)),
          h('div', { className: 'stet-v8-progress-track', role: 'progressbar', 'aria-valuenow': censusProgress.completionPercent, 'aria-valuemin': 0, 'aria-valuemax': 100 },
            h('div', { className: 'stet-v8-progress-fill', style: { width: `${censusProgress.completionPercent}%` } })),
          !censusProgress.seeded
            ? h('div', null,
              h('p', { style: { margin: '6px 0 10px' } },
                'Populate your local Field and shared canonical anchors across 30 prompts (Calibration & Taste, Foundations & Tensions, and the strictly local Inner Chamber).'),
              h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btn-primary',
                'data-v8-seed-census': '',
                disabled: busy || censusLoading,
                onClick: () => { void handleSeedCensus() },
              }, 'Start Genesis Census (30 prompts)'))
            : h('div', { className: 'stet-v8-row', role: 'group', 'aria-label': 'Filter Census prompts by tier' },
              h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btn-sm' + (tierFilter === 0 ? ' stet-v8-btn-primary' : ''),
                'data-v8-tier-filter': 'all',
                onClick: () => setTierFilter(0),
              }, `All Tiers (${censusProgress.answeredCount}/${censusProgress.totalPrompts})`),
              ...censusProgress.tiers.map((t) => h('button', {
                key: t.tier,
                type: 'button',
                className: 'stet-v8-btn stet-v8-btn-sm' + (tierFilter === t.tier ? ' stet-v8-btn-primary' : ''),
                'data-v8-tier-filter': String(t.tier),
                onClick: () => setTierFilter(t.tier),
              }, `${t.label} (${t.answered}/${t.total})`))),
        ),
        censusLoading && !censusRaw ? h('p', null, 'Loading Genesis Census…') : null,
        censusProgress.seeded
          ? filteredPrompts.map((prompt) => h(CensusPromptCard, {
            key: prompt.id,
            prompt,
            busy,
            onVote: handleCensusVote,
            onSubmitText: handleCensusTextAnswer,
          }))
          : null,
      ) : null,

      /* -------------------------- TAB 3: CREDO & SYNC ------------------------- */
      activeTab === 'credo' ? h('section', { 'data-v8-credo': '' },
        h('div', { className: 'stet-v8-panel-card' },
          h('h2', { className: 'stet-v8-section-title' }, 'Render Living Credo'),
          h('div', { className: 'stet-v8-note' },
            'Privacy guarantee: ',
            h('code', null, 'vault_only'),
            ' nodes (including all Tier 3 Inner Chamber answers) and any arrows touching them never leave your local vault and are never included in rendered Credos or ',
            h('code', null, '.stet.jsonl'),
            ' exports.'),
          h('div', { className: 'stet-v8-row', style: { marginBottom: '10px' } },
            h('label', null,
              'Format: ',
              h('select', {
                className: 'stet-v8-select',
                'data-v8-credo-format': '',
                value: credoFormat,
                disabled: busy,
                onChange: (event) => setCredoFormat(event.target.value),
              },
                h('option', { value: 'markdown' }, 'Markdown Card (.md)'),
                h('option', { value: 'jsonl' }, 'Signed Stream (.stet.jsonl)'))),
            h('label', { className: 'stet-v8-row', style: { cursor: 'pointer' } },
              h('input', {
                type: 'checkbox',
                'data-v8-credo-staged': '',
                checked: includeStaged,
                disabled: busy,
                onChange: (event) => setIncludeStaged(event.target.checked),
              }),
              'Include staged nodes'),
            h('button', {
              type: 'button',
              className: 'stet-v8-btn stet-v8-btn-primary',
              'data-v8-render-credo': '',
              disabled: busy,
              onClick: () => { void handleRenderCredo() },
            }, 'Render Living Credo'),
            h('button', {
              type: 'button',
              className: 'stet-v8-btn',
              'data-v8-export-jsonl': '',
              disabled: busy,
              onClick: () => { void handleExportJsonl() },
            }, 'Export Public .stet.jsonl'),
          ),
          credoOutput ? h('div', null,
            h('textarea', {
              className: 'stet-v8-textarea',
              'data-v8-credo-output': '',
              'aria-label': 'Rendered Living Credo output',
              readOnly: true,
              style: { minHeight: '140px', fontFamily: 'ui-monospace, SFMono-Regular, Menlo, monospace', fontSize: '12px' },
              value: credoOutput,
            }),
            h('div', { className: 'stet-v8-row', style: { marginTop: '8px', justifyContent: 'flex-end' } },
              h('button', {
                type: 'button',
                className: 'stet-v8-btn',
                onClick: () => { void handleCopyCredo() },
              }, 'Copy'),
              downloadHref ? h('a', {
                className: 'stet-v8-btn',
                href: downloadHref,
                download: downloadName,
                style: { textDecoration: 'none' },
              }, `Download ${downloadName}`) : null),
          ) : null,
        ),

        h('div', { className: 'stet-v8-panel-card' },
          h('h2', { className: 'stet-v8-section-title' }, 'Import / Diff Peer .stet.jsonl'),
          h('p', { style: { margin: '0 0 8px', fontSize: '13px', opacity: 0.82 } },
            'Paste a peer’s signed .stet.jsonl slice to verify BIP-340 signatures and compare shared Census prompts or import into untrusted peer slice context.'),
          h('textarea', {
            className: 'stet-v8-textarea',
            'data-v8-peer-jsonl': '',
            'aria-label': 'Peer .stet.jsonl stream',
            placeholder: '{"v":1,"record":"node",...}\n{"v":1,"record":"arrow",...}',
            style: { minHeight: '110px', fontFamily: 'ui-monospace, SFMono-Regular, Menlo, monospace', fontSize: '12px' },
            value: peerJsonl,
            onChange: (event) => setPeerJsonl(event.target.value),
          }),
          h('div', { className: 'stet-v8-row', style: { marginTop: '8px', justifyContent: 'flex-end' } },
            h('button', {
              type: 'button',
              className: 'stet-v8-btn stet-v8-btn-primary',
              'data-v8-diff-census': '',
              disabled: busy || peerJsonl.trim().length === 0,
              onClick: () => { void handleDiffCensus() },
            }, 'Diff Credos'),
            h('button', {
              type: 'button',
              className: 'stet-v8-btn',
              'data-v8-import-jsonl': '',
              disabled: busy || peerJsonl.trim().length === 0,
              onClick: () => { void handleImportPeer() },
            }, 'Import Peer Slice')),

          normalizedDiff ? h('div', { 'data-v8-diff-result': '', style: { marginTop: '14px' } },
            h('div', { className: 'stet-v8-diff-grid' },
              h('div', { className: 'stet-v8-stat' },
                h('div', { className: 'stet-v8-stat-num' }, String(normalizedDiff.sharedPromptCount)),
                h('div', { className: 'stet-v8-stat-label' }, 'Shared Prompts')),
              h('div', { className: 'stet-v8-stat' },
                h('div', { className: 'stet-v8-stat-num' }, String(normalizedDiff.agreements.length)),
                h('div', { className: 'stet-v8-stat-label' }, 'Agreements')),
              h('div', { className: 'stet-v8-stat' },
                h('div', { className: 'stet-v8-stat-num' }, String(normalizedDiff.divergences.length)),
                h('div', { className: 'stet-v8-stat-label' }, 'Productive Divergences')),
              h('div', { className: 'stet-v8-stat' },
                h('div', { className: 'stet-v8-stat-num' }, String(normalizedDiff.synthesisOpportunities.length)),
                h('div', { className: 'stet-v8-stat-label' }, 'Synthesis Opportunities'))),
            normalizedDiff.agreements.length > 0 ? h('div', { style: { marginTop: '10px' } },
              h('strong', null, 'Agreements'),
              h('ul', null, normalizedDiff.agreements.map((item, idx) =>
                h('li', { key: `agree-${idx}` }, describeDiffItem(item, idx))))) : null,
            normalizedDiff.divergences.length > 0 ? h('div', { style: { marginTop: '10px' } },
              h('strong', null, 'Productive Divergences'),
              h('ul', null, normalizedDiff.divergences.map((item, idx) =>
                h('li', { key: `div-${idx}` }, describeDiffItem(item, idx))))) : null,
            normalizedDiff.synthesisOpportunities.length > 0 ? h('div', { style: { marginTop: '10px' } },
              h('strong', null, 'Synthesis Opportunities'),
              h('ul', null, normalizedDiff.synthesisOpportunities.map((item, idx) =>
                h('li', { key: `syn-${idx}` }, describeDiffItem(item, idx))))) : null,
          ) : null,

          importResult ? h('div', { className: 'stet-v8-note', 'data-v8-import-result': '', style: { marginTop: '12px' } },
            typeof importResult === 'string'
              ? importResult
              : `Imported peer slice into untrusted context (${importResult.nodes_imported ?? importResult.nodes ?? 0} nodes, ${importResult.arrows_imported ?? importResult.arrows ?? 0} arrows).`) : null,
        ),
      ) : null,
    )
  }
}
