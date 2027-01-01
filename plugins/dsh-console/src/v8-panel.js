// The v8 Memome & Protocol Console (`src/v8-panel.js`) — Sidebar `Stet` page over `/api/stet-v8`.
//
// Four streamlined tabs (Surface 2 of the v8 two-surface user journey):
// 1. **Memome · Radial Hasse** (default) — Concentric Radial Hasse Astrolabe over the vault's
//    pure `#meme` argument web (`get_meme_web`) and empirical memosome strands (`get_memome_strands`),
//    with reconvergence diamonds, Focus Cone lineage isolation, live epigenetic flag controls
//    (`promote` / `inhibit` / `insulator`), Subconscious Crawler Inbox triage, and Chronology Shifts.
// 2. **Field & Arrows** — Collapse-safe DAG thread tree (lazy-loaded on tab activation) +
//    Associative & Proposed Bot Arrows curation and creation.
// 3. **Genesis Census v1** — 30 deterministic RFC 8785 JCS content-addressed Tier 1–3 prompts.
// 4. **Credo & `.stet.jsonl` Wire** — Live `export_jsonl` Living Credo preview, role-based Model
//    Routing & AI Posture rules, and Verify & Diff Peer `.stet.jsonl`.

import {
  CENSUS_TIERS,
  GENESIS_CENSUS_ID,
  GENESIS_CENSUS_MANIFEST,
  GENESIS_CENSUS_PROMPTS,
  buildLivingCredo,
  diffPeerImport,
  indexCensusResponses,
} from './v8-census.js'
import { createV8MemomeMap } from './v8-memome-map.js'
import { renderCjk } from '../../../packages/ui-shared/src/cjk-bridge.js'
import { hasDraftBridge, openDocInDraft } from '../../../packages/ui-shared/src/draft-bridge.js'
import {
  ACTIVE_MODE_PROFILES,
  ARROW_ROLES,
  COMPOSER_DRAFT_BLOCK,
  CORE_ARROW_TYPES_BY_ROLE,
  FIELD_API,
  buildFieldThread,
  callFieldHost,
  draftsByDocument,
  isValidArrowType,
  nodeProvenance,
  nodeTitle,
  normalizeFieldState,
  parseArrowMeta,
  parseLocalMeta,
  parseNodeMeta,
  readerNodeBody,
  splitDshFieldState,
} from '../../../packages/ui-shared/src/v8-field.js'

export { FIELD_API, callFieldHost }

/** The node ids a settle outcome minted, for notices and tests. */
export function settledNodeIds(outcome) {
  return Array.isArray(outcome?.settled) ? outcome.settled.map((block) => block.node_id) : []
}

/**
 * Resolve default visibility for a Genesis Census prompt: Tier 3 Inner Chamber responses are
 * always locked `vault_only`, while Tier 1 & 2 responses default to `public`.
 */
export function censusPromptVisibility(prompt) {
  if (prompt?.defaultVisibility === 'vault_only' || Number(prompt?.tier) === 3) {
    return 'vault_only'
  }
  return 'public'
}

const FIELD_CSS = `
 .stet-v8-shell {
   box-sizing: border-box;
   flex: 1 1 auto;
   min-height: 0;
   width: 100%;
   max-width: 1180px;
   margin: 0 auto;
   padding: 28px clamp(18px, 4vw, 32px) 72px;
   overflow-y: auto;
   color-scheme: dark;
   background: var(--dsw-alias-bg-base, rgb(21, 21, 23));
   color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
   font-family: var(--dsw-font-family, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif);
 }
 [data-platform="darwin"] .stet-v8-shell { padding-top: calc(28px + var(--dsh-frame-top-clearance, 0px)); }
 .stet-v8-head { display: flex; flex-wrap: wrap; align-items: center; gap: 10px; margin-bottom: 14px; }
 .stet-v8-title { font-size: 22px; font-weight: 600; letter-spacing: -0.015em; margin: 0 8px 0 0; }
 .stet-v8-sub { color: var(--dsw-alias-label-tertiary, rgb(173, 178, 184)); font-size: 12px; margin-right: auto; }
 .stet-v8-tabs {
   display: inline-flex;
   flex-wrap: wrap;
   gap: 2px;
   padding: 3px;
   margin-bottom: 16px;
   border-radius: var(--dsw-radius-md, 12px);
   background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08));
 }
 .stet-v8-tab {
   border: 0;
   background: transparent;
   border-radius: var(--dsw-radius-sm, 8px);
   padding: 5px 14px;
   cursor: pointer;
   color: var(--dsw-alias-label-secondary, rgb(207, 211, 214));
   font: inherit;
   font-size: 12.5px;
   font-weight: 500;
   transition: background 120ms ease, color 120ms ease;
 }
 .stet-v8-tab:hover { color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
 .stet-v8-tab[aria-selected="true"] {
   background: var(--dsw-alias-bg-layer-2, rgb(44, 44, 46));
   color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
   box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12)), 0 1px 3px rgba(0, 0, 0, 0.28);
   font-weight: 500;
 }
 .stet-v8-btn {
   border: 0;
   box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
   background: transparent;
   border-radius: var(--dsw-radius-sm, 8px);
   padding: 5px 11px;
   cursor: pointer;
   color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
   font: inherit;
   font-size: 12.5px;
   font-weight: 500;
   transition: background 120ms ease;
 }
 .stet-v8-btn:hover:not(:disabled) { background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08)); }
 .stet-v8-btn[aria-pressed="true"] {
   background: var(--dsw-alias-interactive-bg-active, rgba(255, 255, 255, 0.14));
   box-shadow: inset 0 0 0 1px var(--dsw-alias-state-business-primary, rgb(122, 170, 255));
 }
 .stet-v8-btn:disabled { opacity: .45; cursor: not-allowed; }
 .stet-v8-btnPrimary {
   background: var(--dsw-alias-button-primary-fill, rgb(249, 250, 251));
   color: var(--dsw-alias-label-primary-foreground, rgb(15, 17, 21));
   box-shadow: none;
   font-weight: 600;
 }
 .stet-v8-btnPrimary:hover:not(:disabled) {
   background: var(--dsw-alias-button-primary-hover, rgb(235, 238, 242));
 }
 .stet-v8-btnSm { padding: 3px 9px; font-size: 11.5px; border-radius: 6px; }
 .stet-v8-select {
   border: 0;
   box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
   background: var(--dsw-specific-input-major, rgb(44, 44, 46));
   border-radius: 6px;
   padding: 4px 8px;
   color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
   font: inherit;
   font-size: 12px;
 }
 .stet-v8-select option {
   background: var(--dsw-alias-bg-layer-2, rgb(44, 44, 46));
   color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
 }
 .stet-v8-tab:focus-visible, .stet-v8-btn:focus-visible, .stet-v8-select:focus-visible, .stet-v8-newDocInput:focus-visible, .stet-v8-textarea:focus-visible {
   outline: 2px solid var(--dsw-alias-state-business-primary, rgb(122, 170, 255));
   outline-offset: -1px;
 }
 .stet-v8-note {
   padding: 10px 13px;
   background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36));
   box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06));
   color: var(--dsw-alias-label-secondary, rgb(207, 211, 214));
   border-radius: var(--dsw-radius-md, 12px);
   margin-bottom: 14px;
   font-size: 12.5px;
   line-height: 1.55;
 }
 .stet-v8-error {
   padding: 10px 12px;
   border-radius: var(--dsw-radius-sm, 8px);
   border-left: 3px solid var(--dsw-alias-state-error-primary, rgb(242, 90, 90));
   background: rgba(242, 90, 90, 0.12);
   color: var(--dsw-alias-state-error-primary, rgb(242, 90, 90));
   margin-bottom: 14px;
   font-size: 13px;
 }
 .stet-v8-notice {
   padding: 9px 12px;
   border-radius: var(--dsw-radius-sm, 8px);
   border-left: 3px solid var(--dsw-alias-state-success-primary, rgb(34, 197, 94));
   background: rgba(34, 197, 94, 0.12);
   color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
   margin-bottom: 14px;
   font-size: 13px;
 }
 .stet-v8-toolbar { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; margin-bottom: 14px; }
 .stet-v8-newDoc { display: flex; flex-wrap: wrap; gap: 8px; margin: 0 0 16px; }
 .stet-v8-newDocInput {
   flex: 1 1 280px;
   min-width: 0;
   padding: 8px 11px;
   border: 0;
   box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
   border-radius: var(--dsw-radius-md, 12px);
   font: inherit;
   font-size: 13.5px;
   background: var(--dsw-specific-input-major, rgb(44, 44, 46));
   color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
 }
 .stet-v8-newDocInput::placeholder, .stet-v8-textarea::placeholder {
   color: var(--dsw-alias-label-caption, rgb(129, 133, 140));
 }
 .stet-v8-card {
   border-left: 1.5px solid var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
   padding: 4px 0 10px 14px;
   margin: 10px 0 10px 2px;
 }
 .stet-v8-body { white-space: pre-wrap; line-height: 1.6; overflow-wrap: anywhere; font-size: 14px; }
 .stet-v8-meta { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; font-size: 12px; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); margin-bottom: 6px; }
 .stet-v8-kicker {
   border: 0.5px solid var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
   background: rgba(255, 255, 255, 0.04);
   color: var(--dsw-alias-label-secondary, rgb(207, 211, 214));
   border-radius: 999px;
   padding: 1px 8px;
   font-size: 11px;
 }
 .stet-v8-kicker--traced {
   border-color: rgba(78, 209, 126, 0.3);
   background: rgba(34, 197, 94, 0.12);
   color: var(--dsw-alias-state-success-secondary, rgb(78, 209, 126));
   font-weight: 600;
 }
 .stet-v8-kicker--signed {
   border-color: rgba(122, 170, 255, 0.3);
   background: rgba(122, 170, 255, 0.12);
   color: var(--dsw-alias-state-business-primary, rgb(122, 170, 255));
 }
 .stet-v8-kicker--untrusted {
   border-color: rgba(247, 173, 49, 0.3);
   background: rgba(245, 158, 11, 0.12);
   color: var(--dsw-alias-state-warn-secondary, rgb(247, 173, 49));
   font-weight: 600;
 }
 .stet-v8-pruned .stet-v8-body { display: none; }
 .stet-v8-pruned .stet-v8-meta::after { content: ' pruned · stub'; opacity: .75; }
 .stet-v8-kids { margin-left: 10px; }
 .stet-v8-actions { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; margin: 6px 0 0; }
 .stet-v8-drafts { margin-top: 8px; display: flex; flex-direction: column; gap: 6px; }
 .stet-v8-draft { padding: 8px 10px; border: 1px dashed var(--dsw-alias-border-l3, rgba(255, 255, 255, 0.16)); background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36)); border-radius: 8px; font-size: 13px; }
 .stet-v8-draftMeta { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; margin-bottom: 4px; font-size: 11.5px; color: var(--dsw-alias-label-tertiary, rgb(173, 178, 184)); }
 .stet-v8-draftText { white-space: pre-wrap; overflow-wrap: anywhere; max-height: 120px; overflow: hidden; }
 .stet-v8-composer { margin-top: 8px; }
 .stet-v8-textarea {
   box-sizing: border-box;
   width: 100%;
   min-height: 92px;
   padding: 9px 11px;
   border: 0;
   box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
   border-radius: var(--dsw-radius-md, 12px);
   font: inherit;
   font-size: 13.5px;
   line-height: 1.55;
   resize: vertical;
   background: var(--dsw-specific-input-major, rgb(44, 44, 46));
   color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
 }
 .stet-v8-section { margin-top: 24px; padding-top: 16px; border-top: 0.5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); }
 .stet-v8-sectionTitle { font-size: 15px; font-weight: 600; margin: 0 0 10px; display: flex; align-items: center; gap: 8px; }
 .stet-v8-arrowForm {
   display: flex;
   flex-wrap: wrap;
   gap: 6px;
   align-items: center;
   padding: 12px;
   background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36));
   border: 0.5px solid var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
   border-radius: var(--dsw-radius-md, 12px);
   margin-bottom: 14px;
 }
 .stet-v8-arrowList { display: flex; flex-direction: column; gap: 8px; }
 .stet-v8-arrowRow {
   display: flex;
   flex-wrap: wrap;
   align-items: center;
   justify-content: space-between;
   gap: 8px;
   padding: 9px 12px;
   background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36));
   border: 0.5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06));
   border-radius: var(--dsw-radius-md, 12px);
   font-size: 12.5px;
 }
 .stet-v8-arrowRow--proposed {
   border-color: rgba(122, 170, 255, 0.35);
   background: rgba(122, 170, 255, 0.08);
 }
 .stet-v8-censusCard {
   padding: 14px 16px;
   background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36));
   border: 0.5px solid var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
   border-radius: var(--dsw-radius-lg, 16px);
   margin-bottom: 10px;
   display: flex;
   flex-direction: column;
   gap: 9px;
 }
 .stet-v8-censusOpt {
   display: flex;
   flex-wrap: wrap;
   align-items: center;
   justify-content: space-between;
   gap: 8px;
   padding: 8px 11px;
   border-radius: var(--dsw-radius-sm, 8px);
   background: var(--dsw-alias-bg-layer-2, rgb(44, 44, 46));
   border: 0.5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06));
   font-size: 12.5px;
 }
 .stet-v8-pre {
   white-space: pre-wrap;
   overflow-wrap: anywhere;
   padding: 12px 14px;
   border-radius: var(--dsw-radius-md, 12px);
   border: 0.5px solid var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
   background: var(--dsw-alias-markdown-code-block, rgb(27, 27, 28));
   color: var(--dsw-alias-label-secondary, rgb(207, 211, 214));
   font-family: var(--ds-font-family-code, "SF Mono", "JetBrains Mono", Menlo, monospace);
   font-size: 12px;
   line-height: 1.55;
   max-height: 360px;
   overflow-y: auto;
 }
`

const FIELD_ROOT_PAGE_SIZE = 30
const FIELD_CHILD_PAGE_SIZE = 16
const FIELD_MAX_RENDER_DEPTH = 12
const FIELD_BODY_PREVIEW_CHARS = 1400
const ARROW_PAGE_SIZE = 40
const ARROW_PICKER_OPTION_CAP = 80
const CONSOLE_DEFAULT_NODE_LIMIT = 400
const CONSOLE_DEFAULT_ARROW_LIMIT = 600
const CONSOLE_MAX_LIMIT = 2000

export function createV8FieldPanel(React, panelOptions = {}) {
  const h = React.createElement
  const RadialHasseMemome = createV8MemomeMap(React)
  const { useCallback, useEffect, useMemo, useRef, useState } = React
  const paletteStore = panelOptions.paletteStore || null

  function errorMessage(err) {
    return err && err.message ? err.message : String(err)
  }

  function copyText(text) {
    try {
      if (typeof navigator !== 'undefined' && navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
        void navigator.clipboard.writeText(text)
        return true
      }
    } catch { /* ignore */ }
    return false
  }

  function downloadFile(filename, content) {
    try {
      if (typeof document === 'undefined' || typeof Blob === 'undefined' || typeof URL === 'undefined') return false
      const blob = new Blob([content], { type: 'application/x-ndjson;charset=utf-8' })
      const url = URL.createObjectURL(blob)
      const anchor = document.createElement('a')
      anchor.href = url
      anchor.download = filename
      document.body.appendChild(anchor)
      anchor.click()
      anchor.remove()
      URL.revokeObjectURL(url)
      return true
    } catch {
      return false
    }
  }

  function FieldNode({
    node,
    parentId = null,
    view,
    state,
    depth,
    ancestors,
    collapsed,
    toggleCollapse,
    expandedBodies,
    toggleBodyExpand,
    expandedKids,
    toggleKidsExpand,
    readerMode,
    composer,
    actions,
    pending,
  }) {
    if (ancestors && ancestors.has(node.id)) {
      return h('div', { className: 'stet-v8-card', 'data-node-cycle-stub': node.id },
        h('div', { className: 'stet-v8-meta' },
          h('span', { className: 'stet-v8-kicker' }, '↺ cycle ref'),
          h('strong', null, nodeTitle(node, 64))))
    }
    const children = view.childrenByParent.get(node.id) || []
    const merges = view.mergeParentsByNode.get(node.id) || []
    const isSecondaryMergeRef = Boolean(parentId && merges.length > 1 && merges[0] !== parentId)
    if (isSecondaryMergeRef) {
      return h('div', { className: 'stet-v8-card', 'data-node-merge-ref': node.id },
        h('div', { className: 'stet-v8-meta' },
          h('span', { className: 'stet-v8-kicker' }, `↳ merge of ${merges.length}`),
          h('strong', null, nodeTitle(node, 72)),
          h('span', { style: { opacity: 0.7 } }, '(expanded under primary parent)')))
    }
    const backlinks = view.backlinksByNode.get(node.id) || []
    const drafts = view.draftsByDoc.get(node.id) || []
    const isPruned = view.prunedIds.has(node.id)
    const isCollapsed = collapsed.has(node.id)
    const meta = parseNodeMeta(node)
    const localMeta = parseLocalMeta(node)
    const prov = nodeProvenance(node)
    const rawVisibleBody = readerMode ? readerNodeBody(node, state, view.prunedIds) : node.content
    const bodyStr = typeof rawVisibleBody === 'string' ? rawVisibleBody : ''
    const isLongBody = bodyStr.length > FIELD_BODY_PREVIEW_CHARS
    const bodyExpanded = Boolean(expandedBodies && expandedBodies.has(node.id))
    const visibleBody = isLongBody && !bodyExpanded
      ? `${bodyStr.slice(0, FIELD_BODY_PREVIEW_CHARS).trimEnd()}…`
      : bodyStr
    const openHere = composer.target === node.id
    const busy = pending !== null
    const uiState = localMeta.ui_state || meta.ui_state || null
    const kidsExpanded = Boolean(expandedKids && expandedKids.has(node.id))
    const visibleChildren = kidsExpanded ? children : children.slice(0, FIELD_CHILD_PAGE_SIZE)
    const remainingChildren = Math.max(0, children.length - visibleChildren.length)
    const nextAncestors = new Set(ancestors || [])
    nextAncestors.add(node.id)

    return h('div', { className: 'stet-v8-card' + (isPruned ? ' stet-v8-pruned' : ''), 'data-node-id': node.id },
      h('div', { className: 'stet-v8-meta' },
        children.length > 0
          ? h('button', {
            type: 'button', className: 'stet-v8-btn stet-v8-btnSm',
            'aria-expanded': isCollapsed ? 'false' : 'true',
            'aria-label': (isCollapsed ? 'Expand ' : 'Collapse ') + nodeTitle(node, 28),
            onClick: () => toggleCollapse(node.id),
          }, isCollapsed ? '[+]' : '[-]')
          : h('span', { 'aria-hidden': 'true' }, '•'),
        h('strong', null, nodeTitle(node, 72)),
        h('span', {
          className: `stet-v8-kicker${prov === 'traced' ? ' stet-v8-kicker--traced' : prov === 'signed' ? ' stet-v8-kicker--signed' : ''}`,
          'data-stet-v8-provenance': prov,
        }, prov),
        h('span', { className: 'stet-v8-kicker' }, node.kind || 'block'),
        node.author_role ? h('span', { className: 'stet-v8-kicker' }, node.author_role) : null,
        localMeta.essay ? h('span', { className: 'stet-v8-kicker' }, '✎ essay') : null,
        localMeta.census_code ? h('span', { className: 'stet-v8-kicker' }, localMeta.census_code) : null,
        uiState ? h('span', { className: 'stet-v8-kicker' }, uiState) : null,
        meta.settled_from ? h('span', { className: 'stet-v8-kicker', title: `settled from block ${meta.settled_from.block_id}` }, 'settled') : null,
        merges.length > 0 ? h('span', { className: 'stet-v8-kicker' }, `merge of ${merges.length}`) : null,
        ...backlinks.slice(0, 6).map((link) => h('span', {
          key: `${link.arrow.id}:${link.direction}`, className: 'stet-v8-kicker', title: link.arrow.id,
        }, `${link.direction === 'out' ? '↗' : '↙'} ${link.type}`)),
      ),
      isCollapsed ? null : [
        h('div', { className: 'stet-v8-body', key: 'body' },
          renderCjk(React, visibleBody),
          isLongBody ? h('div', { style: { marginTop: '4px' } },
            h('button', {
              type: 'button',
              className: 'stet-v8-btn stet-v8-btnSm',
              onClick: () => toggleBodyExpand(node.id),
            }, bodyExpanded ? 'Collapse text' : `Show full text (${bodyStr.length.toLocaleString()} chars)`)) : null),
        readerMode ? null : h('div', { className: 'stet-v8-actions', key: 'actions' },
          !node.parent_id ? h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btnSm',
            'data-stet-v8-open-palette': node.id,
            disabled: busy,
            onClick: () => actions.openInPalette(node.id),
          }, 'Open in Draft') : null,
          h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btnSm',
            'data-stet-v8-prune': node.id,
            disabled: busy,
            onClick: () => { void actions.togglePruneNode(node.id, isPruned) },
          }, isPruned ? 'Restore' : 'Prune'),
          h('button', {
            type: 'button', className: 'stet-v8-btn stet-v8-btnSm', disabled: busy,
            'aria-expanded': openHere ? 'true' : 'false',
            onClick: () => composer.toggle(node.id),
          }, openHere ? 'Close draft' : 'Draft under this node'),
          h('button', {
            type: 'button', className: 'stet-v8-btn stet-v8-btnSm', disabled: busy,
            onClick: () => actions.settle(node.id, drafts.map((draft) => draft.block_id)),
          }, drafts.length > 0 ? `Settle ${drafts.length} draft${drafts.length === 1 ? '' : 's'}` : 'Settle'),
        ),
        openHere ? h('div', { className: 'stet-v8-composer', key: 'composer' },
          h('label', { className: 'stet-v8-draftMeta' },
            `Draft block “${COMPOSER_DRAFT_BLOCK}” under ${node.id.slice(0, 12)}… — saved on the scratchpad until you settle it`),
          h('textarea', {
            className: 'stet-v8-textarea',
            'aria-label': 'Draft text',
            'data-stet-v8-draft-input': node.id,
            value: composer.text,
            disabled: busy,
            onChange: (event) => composer.edit(event.target.value),
          }),
          h('div', { className: 'stet-v8-actions' },
            h('button', {
              type: 'button', className: 'stet-v8-btn', disabled: busy || composer.text.trim() === '',
              onClick: () => actions.saveDraft(node.id, composer.text),
            }, 'Save draft'),
            h('button', {
              type: 'button', className: 'stet-v8-btn stet-v8-btnPrimary', disabled: busy || composer.text.trim() === '',
              onClick: () => actions.settleDraft(node.id, composer.text),
            }, 'Save & settle'),
            h('button', {
              type: 'button', className: 'stet-v8-btn', disabled: busy,
              onClick: () => composer.close(),
            }, 'Cancel'),
          ),
        ) : null,
        drafts.length > 0 ? h('div', { className: 'stet-v8-drafts', key: 'drafts' },
          drafts.map((draft) => h('div', { key: `${draft.doc_id}:${draft.block_id}`, className: 'stet-v8-draft', 'data-stet-v8-draft': `${draft.doc_id}:${draft.block_id}` },
            h('div', { className: 'stet-v8-draftMeta' },
              h('span', { className: 'stet-v8-kicker' }, 'live draft'),
              h('span', null, draft.block_id),
              h('span', { className: 'stet-v8-kicker' }, draft.kind || 'paragraph'),
              h('span', { title: draft.head_hash }, `head ${(draft.head_hash || '').slice(0, 10) || '—'}`)),
            h('div', { className: 'stet-v8-draftText' }, renderCjk(React, draft.content)),
            readerMode ? null : h('div', { className: 'stet-v8-actions' },
              h('button', {
                type: 'button', className: 'stet-v8-btn stet-v8-btnPrimary', disabled: busy,
                onClick: () => actions.settle(node.id, [draft.block_id]),
              }, 'Settle'),
              h('button', {
                type: 'button', className: 'stet-v8-btn', disabled: busy,
                onClick: () => actions.discard(node.id, draft.block_id),
              }, 'Discard'),
            ),
          )),
        ) : null,
        children.length > 0 ? h('div', { className: 'stet-v8-kids', key: 'kids' },
          depth >= FIELD_MAX_RENDER_DEPTH
            ? h('div', { className: 'stet-v8-meta', style: { opacity: 0.72 } },
              `${children.length} deeper nested node(s) omitted at depth ${depth}.`)
            : [
              ...visibleChildren.map((childId) => {
                const child = view.nodesById.get(childId)
                return child
                  ? h(FieldNode, {
                    key: child.id,
                    node: child,
                    parentId: node.id,
                    view,
                    state,
                    depth: depth + 1,
                    ancestors: nextAncestors,
                    collapsed,
                    toggleCollapse,
                    expandedBodies,
                    toggleBodyExpand,
                    expandedKids,
                    toggleKidsExpand,
                    readerMode,
                    composer,
                    actions,
                    pending,
                  })
                  : null
              }),
              remainingChildren > 0 ? h('div', { key: 'more-kids', style: { marginTop: '4px' } },
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnSm',
                  onClick: () => toggleKidsExpand(node.id),
                }, `Show ${remainingChildren} more child node${remainingChildren === 1 ? '' : 's'}`)) : null,
            ]) : null,
      ],
    )
  }

  function ArrowsSection({ state, readerMode, busy, actions, counts, onLoadMoreVaultArrows, loading }) {
    const nodes = state?.nodes || []
    const arrows = state?.arrows || []
    const nodesById = useMemo(() => new Map(nodes.map((n) => [n.id, n])), [nodes])

    const [sourceId, setSourceId] = useState('')
    const [targetId, setTargetId] = useState('')
    const [role, setRole] = useState('associative')
    const [type, setType] = useState('supports')
    const [customType, setCustomType] = useState('')
    const [rationale, setRationale] = useState('')
    const [pickerQuery, setPickerQuery] = useState('')
    const [statusFilter, setStatusFilter] = useState('all')
    const [arrowQuery, setArrowQuery] = useState('')
    const [visibleCount, setVisibleCount] = useState(ARROW_PAGE_SIZE)

    const roleTypes = CORE_ARROW_TYPES_BY_ROLE[role] || []
    const effectiveType = role === 'associative' && type === '__custom__' ? customType.trim() : type
    const canSubmit = Boolean(sourceId && targetId && isValidArrowType(role, effectiveType) && !busy)

    const proposedCount = useMemo(() => arrows.filter((a) => a.status === 'proposed').length, [arrows])
    const canonCount = useMemo(() => arrows.filter((a) => (a.status || 'canon') === 'canon').length, [arrows])
    const prunedCount = useMemo(() => arrows.filter((a) => a.status === 'pruned').length, [arrows])

    const labelFor = useCallback((id) => {
      const n = nodesById.get(id)
      return n ? nodeTitle(n, 38) : `${String(id).slice(0, 12)}…`
    }, [nodesById])

    // Cap node-picker <option> lists to prevent WebView layout freezes when hundreds/thousands of
    // nodes are loaded, while always keeping currently selected source/target IDs selectable.
    const pickerNodes = useMemo(() => {
      const needle = pickerQuery.trim().toLowerCase()
      const matched = needle
        ? nodes.filter((n) =>
          String(n.content || '').toLowerCase().includes(needle)
          || String(n.id || '').toLowerCase().includes(needle)
          || String(n.kind || '').toLowerCase().includes(needle))
        : nodes
      const capped = matched.slice(0, ARROW_PICKER_OPTION_CAP)
      const capIds = new Set(capped.map((n) => n.id))
      for (const pinnedId of [sourceId, targetId]) {
        if (pinnedId && !capIds.has(pinnedId) && nodesById.has(pinnedId)) {
          capped.unshift(nodesById.get(pinnedId))
          capIds.add(pinnedId)
        }
      }
      return { items: capped, totalMatching: matched.length }
    }, [nodes, nodesById, pickerQuery, sourceId, targetId])

    const filteredArrows = useMemo(() => {
      const needle = arrowQuery.trim().toLowerCase()
      const matching = arrows.filter((a) => {
        const st = a.status || 'canon'
        if (statusFilter !== 'all' && st !== statusFilter) return false
        if (!needle) return true
        const meta = parseArrowMeta(a)
        const rat = a.rationale || meta.rationale || ''
        const hay = `${a.role}.${a.type} ${st} ${labelFor(a.source_id)} ${labelFor(a.target_id)} ${rat}`.toLowerCase()
        return hay.includes(needle)
      })
      const proposed = matching.filter((a) => a.status === 'proposed')
      const others = matching.filter((a) => a.status !== 'proposed')
      return [...proposed, ...others]
    }, [arrows, statusFilter, arrowQuery, labelFor])

    useEffect(() => {
      setVisibleCount(ARROW_PAGE_SIZE)
    }, [statusFilter, arrowQuery])

    const visibleArrows = filteredArrows.slice(0, visibleCount)
    const remainingArrows = Math.max(0, filteredArrows.length - visibleArrows.length)

    return h('section', { className: 'stet-v8-section', 'data-stet-v8-arrows-section': '' },
      h('h2', { className: 'stet-v8-sectionTitle' },
        counts?.truncated_arrows
          ? `Field Arrows (${arrows.length} loaded of ${counts.total_matching_arrows})`
          : `Field Arrows (${arrows.length})`,
        proposedCount > 0
          ? h('span', { className: 'stet-v8-kicker stet-v8-kicker--signed' }, `${proposedCount} proposed`)
          : null),

      !readerMode && nodes.length > 0 ? h('form', {
        className: 'stet-v8-arrowForm',
        'data-stet-v8-create-arrow': '',
        onSubmit: async (event) => {
          event.preventDefault()
          if (!canSubmit) return
          const ok = await actions.createArrow({
            source_id: sourceId,
            target_id: targetId,
            role,
            type: effectiveType,
            ...(rationale.trim() ? { rationale: rationale.trim() } : {}),
          })
          if (ok) {
            setRationale('')
            setCustomType('')
          }
        },
      },
      nodes.length > ARROW_PICKER_OPTION_CAP ? h('input', {
        type: 'search',
        className: 'stet-v8-select',
        'aria-label': 'Filter source and target node pickers',
        'data-stet-v8-arrow-picker-filter': '',
        placeholder: `Filter ${nodes.length} nodes (showing ${pickerNodes.items.length})…`,
        value: pickerQuery,
        onChange: (event) => setPickerQuery(event.target.value),
      }) : null,
      h('select', {
        className: 'stet-v8-select',
        'aria-label': 'Arrow source node',
        'data-stet-v8-arrow-source': '',
        value: sourceId,
        onChange: (event) => setSourceId(event.target.value),
      },
      h('option', { value: '' }, 'Source node…'),
      pickerNodes.items.map((n) => h('option', { key: n.id, value: n.id }, nodeTitle(n, 40)))),
      h('select', {
        className: 'stet-v8-select',
        'aria-label': 'Arrow role',
        'data-stet-v8-arrow-role': '',
        value: role,
        onChange: (event) => {
          const nextRole = event.target.value
          setRole(nextRole)
          const nextCore = CORE_ARROW_TYPES_BY_ROLE[nextRole] || []
          setType(nextCore[0] || '')
        },
      }, ARROW_ROLES.map((r) => h('option', { key: r, value: r }, r))),
      h('select', {
        className: 'stet-v8-select',
        'aria-label': 'Arrow type',
        'data-stet-v8-arrow-type': '',
        value: type,
        onChange: (event) => setType(event.target.value),
      },
      ...roleTypes.map((t) => h('option', { key: t, value: t }, t)),
      role === 'associative' ? h('option', { value: '__custom__' }, 'prefix:name…') : null),
      role === 'associative' && type === '__custom__' ? h('input', {
        type: 'text',
        className: 'stet-v8-select',
        'aria-label': 'Custom namespaced predicate',
        'data-stet-v8-arrow-custom-type': '',
        placeholder: 'domain:predicate',
        value: customType,
        onChange: (event) => setCustomType(event.target.value),
      }) : null,
      h('select', {
        className: 'stet-v8-select',
        'aria-label': 'Arrow target node',
        'data-stet-v8-arrow-target': '',
        value: targetId,
        onChange: (event) => setTargetId(event.target.value),
      },
      h('option', { value: '' }, 'Target node…'),
      pickerNodes.items.map((n) => h('option', { key: n.id, value: n.id }, nodeTitle(n, 40)))),
      h('input', {
        type: 'text',
        className: 'stet-v8-select',
        'aria-label': 'Arrow rationale',
        'data-stet-v8-arrow-rationale': '',
        placeholder: 'Rationale (optional)…',
        value: rationale,
        onChange: (event) => setRationale(event.target.value),
      }),
      h('button', {
        type: 'submit',
        className: 'stet-v8-btn stet-v8-btnPrimary stet-v8-btnSm',
        'data-stet-v8-arrow-submit': '',
        disabled: !canSubmit,
      }, 'Create arrow')) : null,

      arrows.length > 0 ? h('div', { className: 'stet-v8-toolbar', style: { marginBottom: '10px' } },
        [
          ['all', `All (${arrows.length})`],
          ['proposed', `Proposed (${proposedCount})`],
          ['canon', `Canon (${canonCount})`],
          ['pruned', `Pruned (${prunedCount})`],
        ].map(([st, lbl]) => h('button', {
          key: st,
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm' + (statusFilter === st ? ' stet-v8-btnPrimary' : ''),
          'data-stet-v8-arrow-filter': st,
          onClick: () => setStatusFilter(st),
        }, lbl)),
        h('input', {
          type: 'search',
          className: 'stet-v8-select',
          style: { minWidth: '170px' },
          'aria-label': 'Filter arrows',
          'data-stet-v8-arrow-search': '',
          placeholder: 'Filter arrows by type or label…',
          value: arrowQuery,
          onChange: (ev) => setArrowQuery(ev.target.value),
        }),
      ) : null,

      visibleArrows.length === 0
        ? h('p', { style: { fontSize: '12.5px', opacity: 0.72 } },
          arrows.length === 0 ? 'No arrows yet.' : 'No arrows match the current filter.')
        : h(React.Fragment, null,
          h('div', { className: 'stet-v8-arrowList' },
            visibleArrows.map((arrow) => {
              const meta = parseArrowMeta(arrow)
              const rat = arrow.rationale || meta.rationale || ''
              const status = arrow.status || 'canon'
              const votes = Number(arrow.votes) || 0
              return h('div', {
                key: arrow.id,
                className: 'stet-v8-arrowRow' + (status === 'proposed' ? ' stet-v8-arrowRow--proposed' : ''),
                'data-stet-v8-arrow': arrow.id,
                'data-stet-v8-arrow-status': status,
              },
              h('div', { style: { display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: '6px' } },
                h('span', { className: 'stet-v8-kicker' }, `${arrow.role}.${arrow.type}`),
                h('strong', null, labelFor(arrow.source_id)),
                h('span', null, '→'),
                h('strong', null, labelFor(arrow.target_id)),
                h('span', { className: 'stet-v8-kicker' }, status),
                h('span', { className: 'stet-v8-kicker', 'data-stet-v8-arrow-votes': arrow.id }, `votes ${votes >= 0 ? `+${votes}` : votes}`),
                rat ? h('span', { style: { opacity: 0.75 } }, `— ${rat}`) : null,
              ),
              readerMode ? null : h('div', { className: 'stet-v8-actions', style: { margin: 0 } },
                status !== 'canon' ? h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnPrimary stet-v8-btnSm',
                  'data-stet-v8-arrow-canon': arrow.id,
                  disabled: busy,
                  onClick: () => { void actions.attestArrow(arrow.id, 'canon') },
                }, 'Canonize') : null,
                status !== 'pruned' ? h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnSm',
                  'data-stet-v8-arrow-prune': arrow.id,
                  disabled: busy,
                  onClick: () => { void actions.attestArrow(arrow.id, 'pruned') },
                }, 'Prune') : null,
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnSm',
                  'data-stet-v8-arrow-up': arrow.id,
                  disabled: busy,
                  onClick: () => { void actions.voteArrow(arrow.id, 1) },
                }, '▲'),
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnSm',
                  'data-stet-v8-arrow-down': arrow.id,
                  disabled: busy,
                  onClick: () => { void actions.voteArrow(arrow.id, -1) },
                }, '▼'),
              ))
            })),
          (remainingArrows > 0 || (counts?.truncated_arrows && typeof onLoadMoreVaultArrows === 'function'))
            ? h('div', { className: 'stet-v8-actions', style: { marginTop: '10px' } },
              remainingArrows > 0 ? h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btnSm',
                'data-stet-v8-arrows-show-more': '',
                onClick: () => setVisibleCount((c) => c + ARROW_PAGE_SIZE),
              }, `Show more arrows (${remainingArrows} remaining)`) : null,
              counts?.truncated_arrows && typeof onLoadMoreVaultArrows === 'function' ? h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btnSm',
                'data-stet-v8-arrows-load-more-vault': '',
                disabled: loading || busy,
                onClick: () => { void onLoadMoreVaultArrows() },
              }, loading ? 'Loading…' : `Load more from vault (${counts.total_matching_arrows - arrows.length} unloaded)`) : null)
            : null),
    )
  }

  function CensusTab({ state, busy, actions }) {
    const [tierFilter, setTierFilter] = useState(0) // 0 = all, 1..3 = tier
    const [openForm, setOpenForm] = useState(null) // { code, kind: 'state'|'fork' }
    const [formText, setFormText] = useState('')

    const censusIndex = useMemo(() => indexCensusResponses(state), [state])
    const visiblePrompts = useMemo(
      () => (tierFilter === 0
        ? GENESIS_CENSUS_PROMPTS
        : GENESIS_CENSUS_PROMPTS.filter((p) => p.tier === tierFilter)),
      [tierFilter],
    )

    return h('section', { 'data-stet-v8-census': '' },
      h('div', { className: 'stet-v8-note' },
        h('strong', null, `${GENESIS_CENSUS_MANIFEST.title}`),
        ` · manifest ${GENESIS_CENSUS_MANIFEST.id.slice(0, 14)}… · `,
        `${censusIndex.answeredCount} / ${censusIndex.totalCount} prompts engaged. `,
        'Every prompt ID is RFC 8785 JCS content-addressed so independent vaults snap together on contact. ',
        'Tier 1 & 2 responses default to public; Tier 3 Inner Chamber responses default to vault_only.'),

      h('div', { className: 'stet-v8-toolbar' },
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm' + (tierFilter === 0 ? ' stet-v8-btnPrimary' : ''),
          onClick: () => setTierFilter(0),
        }, `All (${GENESIS_CENSUS_PROMPTS.length})`),
        ...CENSUS_TIERS.map((tier) => h('button', {
          key: tier.tier,
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm' + (tierFilter === tier.tier ? ' stet-v8-btnPrimary' : ''),
          'data-stet-census-tier': tier.tier,
          onClick: () => setTierFilter(tier.tier),
        }, `${tier.title} (10)`))),

      visiblePrompts.map((prompt) => {
        const bucket = censusIndex.byCode.get(prompt.code)
        const isStateOpen = openForm && openForm.code === prompt.code && openForm.kind === 'state'
        const isForkOpen = openForm && openForm.code === prompt.code && openForm.kind === 'fork'
        return h('article', {
          key: prompt.code,
          className: 'stet-v8-censusCard',
          'data-stet-census-prompt': prompt.code,
          'data-stet-census-jcs-id': prompt.id,
        },
        h('div', { className: 'stet-v8-meta', style: { marginBottom: 0 } },
          h('strong', null, `${prompt.code} · ${prompt.topic}`),
          h('span', { className: 'stet-v8-kicker', title: prompt.id }, `jcs ${prompt.id.slice(0, 10)}…`),
          bucket?.answered ? h('span', { className: 'stet-v8-kicker stet-v8-kicker--traced' }, 'engaged') : null,
        ),
        h('div', { style: { fontSize: '14px', fontWeight: 500, lineHeight: 1.45 } }, prompt.prompt),

        // Starter options (1-click Vote)
        h('div', { style: { display: 'flex', flexDirection: 'column', gap: '5px' } },
          prompt.options.map((opt) => {
            const currentVote = bucket?.votes?.[opt.key] || null
            return h('div', { key: opt.key, className: 'stet-v8-censusOpt' },
              h('span', null, `${opt.key.toUpperCase()}. ${opt.text}`),
              h('div', { className: 'stet-v8-actions', style: { margin: 0 } },
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnSm' + (currentVote === 'prefers' ? ' stet-v8-btnPrimary' : ''),
                  'data-stet-census-vote': `${prompt.code}:${opt.key}:prefers`,
                  disabled: busy,
                  onClick: () => { void actions.voteCensus(prompt, opt, 'prefers', bucket) },
                }, 'Prefer'),
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnSm' + (currentVote === 'rejects' ? ' stet-v8-btnPrimary' : ''),
                  'data-stet-census-vote': `${prompt.code}:${opt.key}:rejects`,
                  disabled: busy,
                  onClick: () => { void actions.voteCensus(prompt, opt, 'rejects', bucket) },
                }, 'Reject')))
          })),

        // Existing stated answers or forks
        bucket?.answers?.length > 0 ? h('div', { style: { fontSize: '12.5px', paddingLeft: '8px', borderLeft: '2px solid var(--dsw-alias-state-success-secondary, rgb(78, 209, 126))' } },
          h('strong', null, 'Your stated position: '),
          bucket.answers[0].content) : null,
        bucket?.forks?.length > 0 ? h('div', { style: { fontSize: '12.5px', paddingLeft: '8px', borderLeft: '2px solid var(--dsw-alias-state-business-primary, rgb(122, 170, 255))' } },
          h('strong', null, 'Your fork: '),
          bucket.forks[0].content) : null,

        // Response speed actions: State / Fork / Craft as Essay in Palette
        h('div', { className: 'stet-v8-actions' },
          h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btnSm',
            'data-stet-census-state-open': prompt.code,
            disabled: busy,
            onClick: () => {
              if (isStateOpen) {
                setOpenForm(null)
              } else {
                setOpenForm({ code: prompt.code, kind: 'state' })
                setFormText(bucket?.answers?.[0]?.content || '')
              }
            },
          }, isStateOpen ? 'Cancel State' : 'State position'),
          h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btnSm',
            'data-stet-census-fork-open': prompt.code,
            disabled: busy,
            onClick: () => {
              if (isForkOpen) {
                setOpenForm(null)
              } else {
                setOpenForm({ code: prompt.code, kind: 'fork' })
                setFormText('')
              }
            },
          }, isForkOpen ? 'Cancel Fork' : 'Fork prompt'),
          h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btnSm',
            'data-stet-census-open-essay': prompt.code,
            disabled: busy,
            onClick: () => { void actions.openCensusEssay(prompt, bucket) },
          }, 'Craft as Essay in Palette'),
        ),

        (isStateOpen || isForkOpen) ? h('div', { className: 'stet-v8-composer' },
          h('textarea', {
            className: 'stet-v8-textarea',
            'aria-label': isForkOpen ? `Fork ${prompt.code}` : `State position on ${prompt.code}`,
            'data-stet-census-input': `${prompt.code}:${openForm.kind}`,
            placeholder: isForkOpen
              ? 'Split a false dichotomy or reframe the prompt itself…'
              : 'Write a concise 1–3 sentence position…',
            value: formText,
            disabled: busy,
            onChange: (event) => setFormText(event.target.value),
          }),
          h('div', { className: 'stet-v8-actions' },
            h('button', {
              type: 'button',
              className: 'stet-v8-btn stet-v8-btnPrimary stet-v8-btnSm',
              'data-stet-census-submit': `${prompt.code}:${openForm.kind}`,
              disabled: busy || formText.trim() === '',
              onClick: async () => {
                const ok = isForkOpen
                  ? await actions.forkCensus(prompt, formText, bucket)
                  : await actions.stateCensus(prompt, formText, bucket)
                if (ok) {
                  setOpenForm(null)
                  setFormText('')
                }
              },
            }, isForkOpen ? 'Save Fork' : 'Save State'))) : null,
        )
      }),
    )
  }

  const MODEL_ROLE_SPECS = [
    {
      role: 'gate',
      title: 'Gate & Burst Gloss (gate)',
      hint: 'Ultra-cheap/fast model for Active Mode G1 NO_OP filtering & high-friction burst glosses. Inherits compile when unset; never hijacks chat.',
      placeholder: 'e.g. google/gemini-2.5-flash-lite or deepseek/deepseek-chat',
    },
    {
      role: 'compile',
      title: 'Ontology & Formula Compiler (compile)',
      hint: 'Cheap structured-JSON model for #meme + 1-line structural formula & arrow extraction. Never hijacks your active chat model.',
      placeholder: 'e.g. deepseek/deepseek-chat or anthropic/claude-haiku-4-5',
    },
    {
      role: 'draft',
      title: 'Margin Synthesis & Distillation (draft)',
      hint: 'Mid/strong model invoked only after gate approves a margin card or on manual sweeps.',
      placeholder: 'e.g. anthropic/claude-sonnet-4-5 (blank = chat fallback)',
    },
    {
      role: 'embed',
      title: 'Semantic Vector Embedder (embed)',
      hint: 'Optional 384-d semantic embedder; falls back to free local Rust FNV-1a vectors when unset.',
      placeholder: 'e.g. text-embedding-3-small',
    },
  ]

  function extractRoleDrafts(overview) {
    const cfg = overview?.config || {}
    const makeSlot = (s) => ({
      route: typeof s?.route === 'string' ? s.route : '',
      endpoint: typeof s?.endpoint === 'string' ? s.endpoint : '',
      api_key_env: typeof s?.api_key_env === 'string' ? s.api_key_env : '',
      enabled: s?.enabled !== false,
    })
    return {
      gate: makeSlot(cfg.gate),
      compile: makeSlot(cfg.compile),
      draft: makeSlot(cfg.draft),
      embed: makeSlot(cfg.embed),
      allow_chat_fallback_for_draft: cfg.allow_chat_fallback_for_draft !== false,
    }
  }

  function CredoWireTab({ state, busy, callV8, setError, setNotice }) {
    const [exportData, setExportData] = useState(null)
    const [exportLoading, setExportLoading] = useState(false)
    const [peerJsonl, setPeerJsonl] = useState('')
    const [peerSliceLabel, setPeerSliceLabel] = useState('')
    const [peerReport, setPeerReport] = useState(null)
    const [importing, setImporting] = useState(false)
    const [postureOverview, setPostureOverview] = useState(() => state?.model_posture || null)
    const [routingOverview, setRoutingOverview] = useState(() => state?.model_routing || null)
    const [roleDrafts, setRoleDrafts] = useState(() => extractRoleDrafts(state?.model_routing || null))
    const [availableProviders, setAvailableProviders] = useState([])
    const [routingSaving, setRoutingSaving] = useState(false)
    const [newPolicyModel, setNewPolicyModel] = useState('')
    const [newPolicyProfile, setNewPolicyProfile] = useState('')
    const [newPolicyCommentOnly, setNewPolicyCommentOnly] = useState(false)
    const [newPolicyAutoAdapt, setNewPolicyAutoAdapt] = useState(true)
    const [policySaving, setPolicySaving] = useState(false)

    useEffect(() => {
      if (state?.model_posture) {
        setPostureOverview(state.model_posture)
      }
    }, [state?.model_posture])

    useEffect(() => {
      if (state?.model_routing) {
        setRoutingOverview(state.model_routing)
        setRoleDrafts(extractRoleDrafts(state.model_routing))
      }
    }, [state?.model_routing])

    useEffect(() => {
      let cancelled = false
      void callV8('list_available_models', {})
        .then((res) => {
          if (!cancelled && Array.isArray(res?.providers)) {
            setAvailableProviders(res.providers)
          }
        })
        .catch(() => {})
      return () => { cancelled = true }
    }, [callV8])

    const updateRoleDraftField = (role, field, value) => {
      setRoleDrafts((prev) => ({
        ...prev,
        [role]: { ...prev[role], [field]: value },
      }))
    }

    const saveRoleRouting = async (role, customSlot = null) => {
      if (routingSaving) return
      setRoutingSaving(true)
      setError(null)
      try {
        const src = customSlot || roleDrafts[role]
        const slot = {
          ...(src.route && src.route.trim() ? { route: src.route.trim() } : {}),
          ...(src.endpoint && src.endpoint.trim() ? { endpoint: src.endpoint.trim() } : {}),
          ...(src.api_key_env && src.api_key_env.trim() ? { api_key_env: src.api_key_env.trim() } : {}),
          enabled: src.enabled !== false,
        }
        const latest = await callV8('set_model_routing', { [role]: slot })
        if (latest && typeof latest === 'object') {
          setRoutingOverview(latest)
          setRoleDrafts(extractRoleDrafts(latest))
        }
        setNotice(`Saved ${role} model routing.`)
      } catch (err) {
        setError(errorMessage(err))
      } finally {
        setRoutingSaving(false)
      }
    }

    const clearRoleRouting = async (role) => {
      if (routingSaving) return
      setRoutingSaving(true)
      setError(null)
      try {
        const latest = await callV8('set_model_routing', { clear_roles: [role] })
        if (latest && typeof latest === 'object') {
          setRoutingOverview(latest)
          setRoleDrafts(extractRoleDrafts(latest))
        }
        setNotice(`Cleared explicit ${role} model override.`)
      } catch (err) {
        setError(errorMessage(err))
      } finally {
        setRoutingSaving(false)
      }
    }

    const toggleDraftChatFallback = async () => {
      if (routingSaving) return
      setRoutingSaving(true)
      setError(null)
      try {
        const nextVal = !roleDrafts.allow_chat_fallback_for_draft
        const latest = await callV8('set_model_routing', { allow_chat_fallback_for_draft: nextVal })
        if (latest && typeof latest === 'object') {
          setRoutingOverview(latest)
          setRoleDrafts(extractRoleDrafts(latest))
        }
        setNotice(`Set draft chat-model fallback to ${nextVal ? 'ON' : 'OFF'}.`)
      } catch (err) {
        setError(errorMessage(err))
      } finally {
        setRoutingSaving(false)
      }
    }

    const saveModelPolicy = async (payload, label) => {
      if (policySaving) return
      setPolicySaving(true)
      setError(null)
      try {
        await callV8('set_model_posture_policy', payload)
        const latest = await callV8('get_model_posture_policies', {})
        if (latest && typeof latest === 'object') setPostureOverview(latest)
        setNotice(label || `Updated AI posture policy for ${payload.model}.`)
      } catch (err) {
        setError(errorMessage(err))
      } finally {
        setPolicySaving(false)
      }
    }

    const resetModelPolicy = async (modelId) => {
      if (policySaving) return
      setPolicySaving(true)
      setError(null)
      try {
        await callV8('delete_model_posture_policy', { model: modelId })
        const latest = await callV8('get_model_posture_policies', {})
        if (latest && typeof latest === 'object') setPostureOverview(latest)
        setNotice(`Reset custom AI posture policy for ${modelId}.`)
      } catch (err) {
        setError(errorMessage(err))
      } finally {
        setPolicySaving(false)
      }
    }

    const loadExport = useCallback(async () => {
      setExportLoading(true)
      try {
        const res = await callV8('export_jsonl', {})
        setExportData(res)
      } catch (err) {
        setError(errorMessage(err))
      } finally {
        setExportLoading(false)
      }
    }, [callV8, setError])

    useEffect(() => {
      void loadExport()
    }, [loadExport])

    const credo = useMemo(() => buildLivingCredo(state, exportData), [state, exportData])

    const verifyPeer = async () => {
      const trimmed = peerJsonl.trim()
      if (!trimmed || importing) return
      setImporting(true)
      setError(null)
      try {
        const imported = await callV8('import_jsonl', { jsonl: trimmed })
        const diff = diffPeerImport(state, imported)
        setPeerReport(diff)
        setNotice(`Verified ${diff.verifiedCount} BIP-340 record(s) from peer ${diff.peerPubkey.slice(0, 14)}… (untrusted_peer).`)
      } catch (err) {
        setError(errorMessage(err))
      } finally {
        setImporting(false)
      }
    }

    const loadPeerSlice = async () => {
      const trimmed = peerJsonl.trim()
      const sliceId = peerSliceLabel.trim().replace(/^@+/, '')
      if (!trimmed || !sliceId || importing) return
      setImporting(true)
      setError(null)
      try {
        const report = await callV8('import_peer_jsonl', { slice_id: sliceId, jsonl: trimmed })
        setNotice(`Loaded peer slice @${report?.slice_id || sliceId} (${report?.imported_nodes ?? 0} verified node(s), trust="untrusted_peer") into isolated peer_slice_records.`)
      } catch (err) {
        setError(errorMessage(err))
      } finally {
        setImporting(false)
      }
    }

    return h('section', { 'data-stet-v8-credo-tab': '' },
      h('div', { className: 'stet-v8-note' },
        'All authored claims, essays, and Census responses are public and export directly to your signed ',
        h('code', null, '.stet.jsonl'),
        ' wire stream and ',
        h('code', null, 'Credo.md'),
        '.'),

      h('div', { className: 'stet-v8-toolbar' },
        h('span', { className: 'stet-v8-kicker stet-v8-kicker--traced', 'data-stet-v8-credo-traced': '' },
          `traced: ${credo.tracedCount}`),
        h('span', { className: 'stet-v8-kicker stet-v8-kicker--signed', 'data-stet-v8-credo-signed': '' },
          `signed: ${credo.signedCount}`),
        h('span', { className: 'stet-v8-kicker' }, `records: ${credo.recordCount}`),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm',
          'data-stet-v8-copy-jsonl': '',
          disabled: exportLoading || !credo.jsonl,
          onClick: () => {
            copyText(credo.jsonl)
            setNotice('Copied verified .stet.jsonl stream to clipboard.')
          },
        }, 'Copy .stet.jsonl'),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm',
          'data-stet-v8-download-jsonl': '',
          disabled: exportLoading || !credo.jsonl,
          onClick: () => {
            downloadFile('credo.stet.jsonl', credo.jsonl)
            setNotice('Downloaded credo.stet.jsonl.')
          },
        }, 'Download .stet.jsonl'),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm',
          'data-stet-v8-copy-credo': '',
          disabled: exportLoading,
          onClick: () => {
            copyText(credo.markdown)
            setNotice('Copied Credo.md to clipboard.')
          },
        }, 'Copy Credo.md'),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm',
          disabled: exportLoading || busy,
          onClick: () => { void loadExport() },
        }, exportLoading ? 'Exporting…' : 'Refresh export'),
      ),

      h('h3', { className: 'stet-v8-sectionTitle' }, 'Living Credo Preview (Credo.md)'),
      h('pre', { className: 'stet-v8-pre', 'data-stet-v8-credo-preview': '' }, renderCjk(React, credo.markdown)),

      h('div', { className: 'stet-v8-section', 'data-stet-v8-model-routing': '' },
        h('h3', { className: 'stet-v8-sectionTitle' },
          'Model Routing by Role (Cheap Plumbing vs. Synthesis)',
          h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btnSm' + (roleDrafts.allow_chat_fallback_for_draft ? ' stet-v8-btnPrimary' : ''),
            'data-stet-v8-draft-chat-fallback': '',
            disabled: routingSaving || busy,
            onClick: () => { void toggleDraftChatFallback() },
          }, roleDrafts.allow_chat_fallback_for_draft ? 'Draft chat fallback: ON' : 'Draft chat fallback: OFF')),
        h('p', { style: { fontSize: '12px', opacity: 0.78, margin: '4px 0 10px' } },
          'Assign cheap models to background gate & compile work. Inside DSH, enter provider/model (e.g. deepseek/deepseek-chat) to reuse DSH credentials; optional endpoint + api_key_env power headless `stet compile --llm` without storing raw secrets.'),
        MODEL_ROLE_SPECS.map((spec) => {
          const draftSlot = roleDrafts[spec.role] || { route: '', endpoint: '', api_key_env: '', enabled: true }
          const eff = routingOverview?.effective?.[spec.role] || null
          return h('div', {
            key: spec.role,
            className: 'stet-v8-censusCard',
            'data-stet-v8-role-card': spec.role,
          },
          h('div', { className: 'stet-v8-meta' },
            h('strong', null, spec.title),
            eff ? h('span', { className: 'stet-v8-kicker stet-v8-kicker--traced', 'data-stet-v8-role-source': spec.role },
              `source: ${eff.source}`) : null,
            eff?.route ? h('span', { className: 'stet-v8-kicker' }, `active: ${eff.route}`) : null,
            eff?.api_key_env ? h('span', { className: 'stet-v8-kicker' },
              `${eff.api_key_env}: ${eff.api_key_present ? 'set' : 'missing'}`) : null,
          ),
          h('div', { style: { fontSize: '12px', opacity: 0.75, marginBottom: '6px' } }, spec.hint),
          h('div', { className: 'stet-v8-newDoc', style: { marginBottom: '6px', flexWrap: 'wrap' } },
            availableProviders.some((p) => Array.isArray(p.models) && p.models.length > 0) ? h('select', {
              className: 'stet-v8-select',
              style: { flex: '1 1 200px' },
              'aria-label': `Pick DSH model for ${spec.role}`,
              'data-stet-v8-role-picker': spec.role,
              value: availableProviders.some((p) => p.models?.some((m) => m.route === draftSlot.route)) ? draftSlot.route : '',
              disabled: routingSaving || busy,
              onChange: (ev) => {
                if (ev.target.value) updateRoleDraftField(spec.role, 'route', ev.target.value)
              },
            },
            h('option', { value: '' }, 'Pick configured DSH model…'),
            availableProviders.map((p) => (
              Array.isArray(p.models) && p.models.length > 0
                ? h('optgroup', { key: p.id, label: p.name || p.id },
                  p.models.map((m) => h('option', { key: m.route, value: m.route }, `${p.id}/${m.id}`)))
                : null
            ))) : null,
            h('input', {
              className: 'stet-v8-newDocInput',
              type: 'text',
              'aria-label': `${spec.role} provider/model route`,
              'data-stet-v8-role-route': spec.role,
              placeholder: spec.placeholder,
              value: draftSlot.route,
              disabled: routingSaving || busy,
              onChange: (ev) => updateRoleDraftField(spec.role, 'route', ev.target.value),
            }),
            h('input', {
              className: 'stet-v8-newDocInput',
              style: { flex: '1 1 200px' },
              type: 'text',
              'aria-label': `${spec.role} headless HTTP endpoint`,
              'data-stet-v8-role-endpoint': spec.role,
              placeholder: 'Optional headless URL (https://…/v1/chat/completions)',
              value: draftSlot.endpoint,
              disabled: routingSaving || busy,
              onChange: (ev) => updateRoleDraftField(spec.role, 'endpoint', ev.target.value),
            }),
            h('input', {
              className: 'stet-v8-newDocInput',
              style: { flex: '0 1 180px' },
              type: 'text',
              'aria-label': `${spec.role} API key env var`,
              'data-stet-v8-role-key-env': spec.role,
              placeholder: 'Key ENV (e.g. DEEPSEEK_API_KEY)',
              value: draftSlot.api_key_env,
              disabled: routingSaving || busy,
              onChange: (ev) => updateRoleDraftField(spec.role, 'api_key_env', ev.target.value),
            }),
          ),
          h('div', { className: 'stet-v8-actions' },
            h('button', {
              type: 'button',
              className: 'stet-v8-btn stet-v8-btnPrimary stet-v8-btnSm',
              'data-stet-v8-role-save': spec.role,
              disabled: routingSaving || busy,
              onClick: () => { void saveRoleRouting(spec.role) },
            }, routingSaving ? 'Saving…' : `Save ${spec.role}`),
            h('button', {
              type: 'button',
              className: 'stet-v8-btn stet-v8-btnSm' + (draftSlot.enabled ? '' : ' stet-v8-btnPrimary'),
              'data-stet-v8-role-toggle': spec.role,
              disabled: routingSaving || busy,
              onClick: () => {
                const nextSlot = { ...draftSlot, enabled: !draftSlot.enabled }
                updateRoleDraftField(spec.role, 'enabled', nextSlot.enabled)
                void saveRoleRouting(spec.role, nextSlot)
              },
            }, draftSlot.enabled ? 'Enabled ✓' : 'Disabled'),
            h('button', {
              type: 'button',
              className: 'stet-v8-btn stet-v8-btnSm',
              'data-stet-v8-role-clear': spec.role,
              disabled: routingSaving || busy,
              onClick: () => { void clearRoleRouting(spec.role) },
            }, 'Clear'),
          ))
        }),
      ),

      h('div', { className: 'stet-v8-section', 'data-stet-v8-model-posture': '' },
        h('h3', { className: 'stet-v8-sectionTitle' },
          'AI Posture & Active Mode Tuning by Model',
          h('span', { className: 'stet-v8-kicker' },
            `session: ${postureOverview?.session_profile || state?.active_profile || 'summoned'}`)),
        Array.isArray(postureOverview?.models) && postureOverview.models.length > 0
          ? postureOverview.models.map((entry) => {
            const emp = entry.empirical_posture
            const explicit = entry.explicit_policy
            return h('div', {
              key: entry.model,
              className: 'stet-v8-censusCard',
              'data-stet-v8-model-row': entry.model,
            },
            h('div', { className: 'stet-v8-meta' },
              h('strong', null, entry.model),
              emp ? h('span', { className: 'stet-v8-kicker stet-v8-kicker--traced' },
                `${emp.posture} (${emp.score})`) : h('span', { className: 'stet-v8-kicker' }, 'no samples yet'),
              h('span', { className: 'stet-v8-kicker' }, `effective: ${entry.effective_profile}`),
              entry.comment_only ? h('span', { className: 'stet-v8-kicker stet-v8-kicker--untrusted' }, 'comment-only') : null,
              entry.auto_adapted ? h('span', { className: 'stet-v8-kicker' }, 'auto-adapted') : null,
              h('span', { className: 'stet-v8-kicker' }, `max ${entry.max_open_cards} card(s) · ${Math.round((entry.cooldown_ms || 0) / 1000)}s cooldown`),
            ),
            emp ? h('div', { style: { fontSize: '12px', opacity: 0.78 } }, emp.summary) : null,
            h('div', { className: 'stet-v8-actions' },
              h('select', {
                className: 'stet-v8-select',
                'aria-label': `Max profile for ${entry.model}`,
                'data-stet-v8-model-max-profile': entry.model,
                value: explicit?.max_profile || '',
                disabled: policySaving || busy,
                onChange: (ev) => {
                  void saveModelPolicy({
                    model: entry.model,
                    max_profile: ev.target.value,
                    comment_only: explicit ? explicit.comment_only : false,
                    auto_adapt: entry.auto_adapt,
                  })
                },
              },
              h('option', { value: '' }, 'Ceiling: Inherit session'),
              h('option', { value: 'summoned' }, 'Ceiling: Summoned only'),
              h('option', { value: 'drafting' }, 'Ceiling: Drafting max'),
              h('option', { value: 'revising' }, 'Ceiling: Revising max')),
              h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btnSm' + (explicit?.comment_only ? ' stet-v8-btnPrimary' : ''),
                'data-stet-v8-model-comment-only': entry.model,
                disabled: policySaving || busy,
                onClick: () => {
                  const nextVal = !(explicit?.comment_only)
                  void saveModelPolicy({
                    model: entry.model,
                    comment_only: nextVal,
                    auto_adapt: entry.auto_adapt,
                  })
                },
              }, explicit?.comment_only ? 'Comment-only: ON' : 'Comment-only: OFF'),
              h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btnSm' + (entry.auto_adapt ? ' stet-v8-btnPrimary' : ''),
                'data-stet-v8-model-auto-adapt': entry.model,
                disabled: policySaving || busy,
                onClick: () => {
                  void saveModelPolicy({
                    model: entry.model,
                    auto_adapt: !entry.auto_adapt,
                  })
                },
              }, entry.auto_adapt ? 'Auto-adapt: ON' : 'Auto-adapt: OFF'),
              explicit ? h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btnSm',
                'data-stet-v8-model-reset': entry.model,
                disabled: policySaving || busy,
                onClick: () => { void resetModelPolicy(entry.model) },
              }, 'Reset rule') : null,
            ))
          })
          : h('p', { style: { fontSize: '12.5px', opacity: 0.75, margin: '4px 0 8px' } },
            'No per-model traces or custom rules yet. Add a model rule below or run Active Mode / DSH turns to populate empirical model posture.'),
        h('form', {
          className: 'stet-v8-newDoc',
          style: { marginTop: '8px', flexWrap: 'wrap' },
          onSubmit: (ev) => {
            ev.preventDefault()
            const trimmed = newPolicyModel.trim()
            if (!trimmed) return
            void saveModelPolicy({
              model: trimmed,
              max_profile: newPolicyProfile,
              comment_only: newPolicyCommentOnly,
              auto_adapt: newPolicyAutoAdapt,
            }).then(() => { setNewPolicyModel('') })
          },
        },
        h('input', {
          className: 'stet-v8-newDocInput',
          type: 'text',
          'aria-label': 'Model ID for posture rule',
          'data-stet-v8-new-policy-model': '',
          placeholder: 'Model ID (e.g. claude-sonnet-5-5 or local-llama-8b)…',
          value: newPolicyModel,
          disabled: policySaving || busy,
          onChange: (ev) => setNewPolicyModel(ev.target.value),
        }),
        h('select', {
          className: 'stet-v8-select',
          'aria-label': 'New model max profile',
          value: newPolicyProfile,
          disabled: policySaving || busy,
          onChange: (ev) => setNewPolicyProfile(ev.target.value),
        },
        h('option', { value: '' }, 'Inherit session'),
        h('option', { value: 'summoned' }, 'Summoned'),
        h('option', { value: 'drafting' }, 'Drafting'),
        h('option', { value: 'revising' }, 'Revising')),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm' + (newPolicyCommentOnly ? ' stet-v8-btnPrimary' : ''),
          disabled: policySaving || busy,
          onClick: () => setNewPolicyCommentOnly((v) => !v),
        }, newPolicyCommentOnly ? 'Comment-only ✓' : 'Comment-only'),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm' + (newPolicyAutoAdapt ? ' stet-v8-btnPrimary' : ''),
          disabled: policySaving || busy,
          onClick: () => setNewPolicyAutoAdapt((v) => !v),
        }, newPolicyAutoAdapt ? 'Auto-adapt ✓' : 'Auto-adapt'),
        h('button', {
          type: 'submit',
          className: 'stet-v8-btn stet-v8-btnPrimary',
          'data-stet-v8-save-model-policy': '',
          disabled: policySaving || busy || newPolicyModel.trim() === '',
        }, policySaving ? 'Saving…' : 'Save model rule')),
      ),

      h('div', { className: 'stet-v8-section' },
        h('h3', { className: 'stet-v8-sectionTitle' },
          'Verify & Diff Peer .stet.jsonl',
          h('span', { className: 'stet-v8-kicker stet-v8-kicker--untrusted' }, 'trust="untrusted_peer"')),
        h('textarea', {
          className: 'stet-v8-textarea',
          'aria-label': 'Peer .stet.jsonl input',
          'data-stet-v8-import-input': '',
          placeholder: 'Paste a peer’s .stet.jsonl lines to verify BIP-340 Schnorr signatures & JCS IDs and diff against your Credo…',
          value: peerJsonl,
          disabled: importing,
          onChange: (event) => setPeerJsonl(event.target.value),
        }),
        h('div', { className: 'stet-v8-actions' },
          h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btnPrimary',
            'data-stet-v8-import-submit': '',
            disabled: importing || peerJsonl.trim() === '',
            onClick: () => { void verifyPeer() },
          }, importing ? 'Verifying signatures…' : 'Verify & Diff Peer .stet.jsonl'),
          h('input', {
            type: 'text',
            className: 'stet-v8-select',
            'aria-label': 'Peer slice handle',
            'data-stet-v8-peer-slice-id': '',
            placeholder: 'Peer handle (e.g. alice)',
            value: peerSliceLabel,
            disabled: importing,
            onChange: (event) => setPeerSliceLabel(event.target.value),
          }),
          h('button', {
            type: 'button',
            className: 'stet-v8-btn',
            'data-stet-v8-load-peer-slice': '',
            disabled: importing || peerJsonl.trim() === '' || peerSliceLabel.trim() === '',
            onClick: () => { void loadPeerSlice() },
          }, 'Load Peer Slice')),

        peerReport ? h('div', {
          className: 'stet-v8-censusCard',
          style: { marginTop: '12px' },
          'data-stet-v8-peer-diff': '',
        },
        h('div', { className: 'stet-v8-meta' },
          h('span', { className: 'stet-v8-kicker stet-v8-kicker--untrusted', 'data-stet-v8-peer-trust': '' },
            peerReport.trust),
          h('strong', null, `Peer ${peerReport.peerPubkey.slice(0, 16)}…`),
          h('span', { className: 'stet-v8-kicker' }, `${peerReport.verifiedCount} verified`),
          peerReport.invalidLines.length > 0
            ? h('span', { className: 'stet-v8-kicker', style: { color: 'var(--dsw-alias-state-error-primary, rgb(242, 90, 90))' } }, `${peerReport.invalidLines.length} invalid rejected`)
            : null,
        ),
        h('div', null,
          h('strong', null, `Agreements (${peerReport.agreements.length})`),
          peerReport.agreements.length === 0
            ? h('p', { style: { margin: '4px 0', opacity: 0.72, fontSize: '12.5px' } }, 'No direct overlaps found yet.')
            : h('ul', { style: { margin: '4px 0', paddingLeft: '18px', fontSize: '12.5px' } },
              peerReport.agreements.map((item, idx) => h('li', { key: idx }, item.label)))),
        h('div', null,
          h('strong', null, `Tensions & Contradictions (${peerReport.tensions.length})`),
          peerReport.tensions.length === 0
            ? h('p', { style: { margin: '4px 0', opacity: 0.72, fontSize: '12.5px' } }, 'No direct contradictions found.')
            : h('ul', { style: { margin: '4px 0', paddingLeft: '18px', fontSize: '12.5px' } },
              peerReport.tensions.map((item, idx) => h('li', { key: idx },
                item.label,
                item.yours && item.peer ? ` (You: “${item.yours}” vs Peer: “${item.peer}”)` : '')))),
        h('div', null,
          h('strong', null, `Peer-Only Claims & Census Answers (${peerReport.peerOnlyAnswers.length})`),
          peerReport.peerOnlyAnswers.length === 0
            ? h('p', { style: { margin: '4px 0', opacity: 0.72, fontSize: '12.5px' } }, 'None.')
            : h('ul', { style: { margin: '4px 0', paddingLeft: '18px', fontSize: '12.5px' } },
              peerReport.peerOnlyAnswers.slice(0, 15).map((item, idx) => h('li', { key: idx },
                `[${item.provenance}] ${item.code ? `${item.code} (${item.topic}): ` : ''}${item.content}`)))),
        ) : null,
      ),
    )
  }

  return function V8FieldPage(props = {}) {
    const [rawState, setRawState] = useState(null)
    const [activeProfile, setActiveProfileState] = useState('summoned')
    const [activeTab, setActiveTab] = useState(() => (
      props.initialTab && ['memome', 'field', 'census', 'credo'].includes(props.initialTab)
        ? props.initialTab
        : 'memome'
    ))
    const [memomeRefreshNonce, setMemomeRefreshNonce] = useState(0)
    const [showDshTurns, setShowDshTurns] = useState(false)
    const [showBursts, setShowBursts] = useState(false)
    const [consoleNodeLimit, setConsoleNodeLimit] = useState(CONSOLE_DEFAULT_NODE_LIMIT)
    const [consoleArrowLimit, setConsoleArrowLimit] = useState(CONSOLE_DEFAULT_ARROW_LIMIT)
    const [fieldQuery, setFieldQuery] = useState('')
    const [fieldKindFilter, setFieldKindFilter] = useState('all')
    const [visibleRootCount, setVisibleRootCount] = useState(FIELD_ROOT_PAGE_SIZE)
    const [expandedBodies, setExpandedBodies] = useState(() => new Set())
    const [expandedKids, setExpandedKids] = useState(() => new Set())
    const [error, setError] = useState(null)
    const [notice, setNotice] = useState(null)
    const [loading, setLoading] = useState(() => (props.initialTab ? props.initialTab !== 'memome' : false))
    const [readerMode, setReaderMode] = useState(false)
    const [collapsed, setCollapsed] = useState(() => new Set())
    const [pending, setPending] = useState(null)
    const [newDocText, setNewDocText] = useState('')
    const [draftTarget, setDraftTarget] = useState(null)
    const [draftText, setDraftText] = useState('')

    useEffect(() => {
      if (props.initialTab && ['memome', 'field', 'census', 'credo'].includes(props.initialTab)) {
        setActiveTab(props.initialTab)
      }
    }, [props.initialTab])

    const mountedRef = useRef(true)
    const requestSeqRef = useRef(0)
    const actionLockRef = useRef(false)
    const consoleFetchOptsRef = useRef({
      includeDshTurns: false,
      includeBursts: false,
      nodeLimit: CONSOLE_DEFAULT_NODE_LIMIT,
      arrowLimit: CONSOLE_DEFAULT_ARROW_LIMIT,
    })
    consoleFetchOptsRef.current = {
      includeDshTurns: showDshTurns,
      includeBursts: showBursts,
      nodeLimit: consoleNodeLimit,
      arrowLimit: consoleArrowLimit,
    }

    useEffect(() => {
      mountedRef.current = true
      return () => { mountedRef.current = false }
    }, [])

    const fetchImpl = panelOptions.fetchImpl
    const callV8 = useCallback(
      (method, params = {}) => callFieldHost(method, params, fetchImpl === undefined ? globalThis.fetch : fetchImpl),
      [fetchImpl],
    )

    const refresh = useCallback(async (override = {}) => {
      const reqSeq = ++requestSeqRef.current
      if (mountedRef.current) setLoading(true)
      const opts = {
        ...consoleFetchOptsRef.current,
        ...(override && typeof override === 'object' ? override : {}),
      }
      try {
        const raw = await callV8('field_state', {
          scope: 'console',
          include_dsh_turns: Boolean(opts.includeDshTurns),
          include_bursts: Boolean(opts.includeBursts),
          node_limit: opts.nodeLimit,
          arrow_limit: opts.arrowLimit,
        })
        if (!mountedRef.current || reqSeq !== requestSeqRef.current) return
        setRawState(raw)
        if (typeof raw?.active_profile === 'string') setActiveProfileState(raw.active_profile)
        // Avoid overwriting a palette-scoped Palette store or flooding it with bulk turns/bursts.
        const currentPaletteScope = paletteStore?.getSnapshot?.()?.fieldState?.scoped
        if (
          paletteStore
          && !opts.includeDshTurns
          && !opts.includeBursts
          && currentPaletteScope !== 'palette'
          && (!Array.isArray(raw?.nodes) || raw.nodes.length <= 1000)
        ) {
          paletteStore.setFieldState(raw)
        }
        setError(null)
      } catch (err) {
        if (!mountedRef.current || reqSeq !== requestSeqRef.current) return
        setError(errorMessage(err))
      } finally {
        if (mountedRef.current && reqSeq === requestSeqRef.current) {
          setLoading(false)
        }
      }
    }, [callV8])

    // Load lightweight Active Mode profile on mount for the header when starting on Memome,
    // and lazy-load full `field_state` only when visiting Field / Census / Credo (or on fallback).
    useEffect(() => {
      if (activeTab !== 'memome' || rawState) return undefined
      let cancelled = false
      void (async () => {
        try {
          const res = await callV8('active_profile', {})
          if (!cancelled && mountedRef.current && typeof res?.active_profile === 'string') {
            setActiveProfileState(res.active_profile)
          }
        } catch { /* ignore when mock host does not implement active_profile */ }
      })()
      return () => { cancelled = true }
    }, [activeTab, rawState, callV8])

    useEffect(() => {
      if (activeTab !== 'memome' && !rawState) {
        void refresh()
      }
    }, [activeTab, rawState, refresh])

    const normalizedState = useMemo(() => (rawState ? normalizeFieldState(rawState) : null), [rawState])
    const { state: filteredState, dshTurnCount, burstCount } = useMemo(
      () => (normalizedState
        ? splitDshFieldState(normalizedState, showDshTurns, showBursts)
        : { state: null, dshTurnCount: 0, burstCount: 0 }),
      [normalizedState, showDshTurns, showBursts],
    )

    const view = useMemo(() => (filteredState ? buildFieldThread(filteredState) : null), [filteredState])
    const draftsByDoc = useMemo(() => (filteredState ? draftsByDocument(filteredState) : new Map()), [filteredState])
    const fieldView = useMemo(() => (view ? { ...view, draftsByDoc } : null), [view, draftsByDoc])

    const toggleCollapse = useCallback((id) => {
      setCollapsed((previous) => {
        const next = new Set(previous)
        if (next.has(id)) next.delete(id)
        else next.add(id)
        return next
      })
    }, [])

    const toggleBodyExpand = useCallback((id) => {
      setExpandedBodies((previous) => {
        const next = new Set(previous)
        if (next.has(id)) next.delete(id)
        else next.add(id)
        return next
      })
    }, [])

    const toggleKidsExpand = useCallback((id) => {
      setExpandedKids((previous) => {
        const next = new Set(previous)
        if (next.has(id)) next.delete(id)
        else next.add(id)
        return next
      })
    }, [])

    const filteredRoots = useMemo(() => {
      if (!fieldView) return []
      const needle = fieldQuery.trim().toLowerCase()
      return fieldView.roots.filter((root) => {
        if (fieldKindFilter === 'essay') {
          const local = parseLocalMeta(root)
          if (local.essay !== true && root.kind !== 'motif') return false
        } else if (fieldKindFilter === 'block') {
          if (root.kind !== 'block') return false
        } else if (fieldKindFilter === 'meme') {
          if (root.kind !== 'meme') return false
        }
        if (!needle) return true
        const hay = `${root.content || ''} ${root.kind || ''} ${root.id || ''}`.toLowerCase()
        if (hay.includes(needle)) return true
        for (const cid of fieldView.childrenByParent.get(root.id) || []) {
          const child = fieldView.nodesById.get(cid)
          if (child && String(child.content || '').toLowerCase().includes(needle)) return true
        }
        return false
      })
    }, [fieldView, fieldQuery, fieldKindFilter])

    useEffect(() => {
      setVisibleRootCount(FIELD_ROOT_PAGE_SIZE)
    }, [fieldQuery, fieldKindFilter, showDshTurns, showBursts])

    const visibleRoots = filteredRoots.slice(0, visibleRootCount)
    const remainingRoots = Math.max(0, filteredRoots.length - visibleRoots.length)
    const consoleCounts = normalizedState?.counts || null

    const handleToggleDshTurns = useCallback(() => {
      const next = !showDshTurns
      setShowDshTurns(next)
      if (rawState?.scoped === 'console') {
        void refresh({ includeDshTurns: next })
      }
    }, [showDshTurns, rawState, refresh])

    const handleToggleBursts = useCallback(() => {
      const next = !showBursts
      setShowBursts(next)
      if (rawState?.scoped === 'console') {
        void refresh({ includeBursts: next })
      }
    }, [showBursts, rawState, refresh])

    const handleLoadMoreVaultNodes = useCallback(() => {
      const nextLimit = Math.min(CONSOLE_MAX_LIMIT, consoleNodeLimit + 400)
      setConsoleNodeLimit(nextLimit)
      void refresh({ nodeLimit: nextLimit })
    }, [consoleNodeLimit, refresh])

    const handleLoadMoreVaultArrows = useCallback(() => {
      const nextLimit = Math.min(CONSOLE_MAX_LIMIT, consoleArrowLimit + 600)
      setConsoleArrowLimit(nextLimit)
      void refresh({ arrowLimit: nextLimit })
    }, [consoleArrowLimit, refresh])

    /** Run one host mutation, then refresh; failures surface in the error box, never throw. */
    const run = useCallback(async (label, work) => {
      if (actionLockRef.current) return false
      actionLockRef.current = true
      if (mountedRef.current) {
        setPending(label)
        setNotice(null)
      }
      try {
        const result = await work()
        await refresh()
        return result === undefined ? true : result
      } catch (err) {
        if (mountedRef.current) setError(errorMessage(err))
        return false
      } finally {
        actionLockRef.current = false
        if (mountedRef.current) setPending(null)
      }
    }, [refresh])

    const composer = useMemo(() => ({
      target: draftTarget,
      text: draftText,
      edit: setDraftText,
      toggle(nodeId) {
        if (draftTarget === nodeId) {
          setDraftTarget(null)
          setDraftText('')
          return
        }
        const existing = (draftsByDoc.get(nodeId) || []).find((draft) => draft.block_id === COMPOSER_DRAFT_BLOCK)
        setDraftTarget(nodeId)
        setDraftText(existing ? existing.content : '')
      },
      close() {
        setDraftTarget(null)
        setDraftText('')
      },
    }), [draftTarget, draftText, draftsByDoc])

    const ensureCensusPromptNode = useCallback(async (prompt, bucket) => {
      if (bucket?.promptNode) return bucket.promptNode
      const censusMeta = {
        census_id: GENESIS_CENSUS_ID,
        census_code: prompt.code,
        census_role: 'prompt',
        census_prompt_jcs_id: prompt.id,
      }
      return callV8('create_document', {
        text: prompt.prompt,
        kind: 'block',
        visibility: censusPromptVisibility(prompt),
        meta: censusMeta,
        local_meta: censusMeta,
      })
    }, [callV8])

    const actions = useMemo(() => ({
      async createDocument(text) {
        const trimmed = text.trim()
        if (trimmed === '') return false
        const node = await run('create_document', () => callV8('create_document', { text: trimmed, visibility: 'public' }))
        if (!node) return false
        setNewDocText('')
        setNotice(`Created document ${node.id.slice(0, 14)}… as an immutable node.`)
        return true
      },
      async togglePruneNode(nodeId, currentlyPruned) {
        const nextUiState = currentlyPruned ? 'canon' : 'pruned'
        const updated = await run('update_local_meta', () => callV8('update_local_meta', {
          node_id: nodeId,
          patch: { ui_state: nextUiState },
        }))
        if (!updated) return false
        setNotice(currentlyPruned ? `Restored node ${nodeId.slice(0, 12)}….` : `Pruned node ${nodeId.slice(0, 12)}….`)
        return true
      },
      openInPalette(nodeId) {
        paletteStore?.openEssay(nodeId)
        if (typeof panelOptions.onOpenInPalette === 'function') {
          panelOptions.onOpenInPalette(nodeId)
          setNotice(`Opened ${nodeId.slice(0, 14)}… in Draft.`)
          return
        }
        if (openDocInDraft(nodeId)) {
          setNotice(`Opened ${nodeId.slice(0, 14)}… in Draft.`)
        } else {
          setNotice('Install/enable @stet/dsh-draft to open essays in the right-panel Draft tab.')
        }
      },
      async createArrow(params) {
        const arrow = await run('create_arrow', () => callV8('create_arrow', params))
        if (!arrow) return false
        setNotice(`Created ${params.role}.${params.type} arrow ${String(arrow.id || '').slice(0, 12)}….`)
        return true
      },
      async attestArrow(arrowId, standing) {
        const res = await run('attest_arrow', () => callV8('attest_arrow', { arrow_id: arrowId, standing }))
        if (!res) return false
        setNotice(`Attested arrow ${arrowId.slice(0, 12)}… as ${standing}.`)
        return true
      },
      async voteArrow(arrowId, delta) {
        const res = await run('vote_arrow', () => callV8('vote_arrow', { arrow_id: arrowId, delta }))
        if (!res) return false
        setNotice(`Recorded vote (${delta > 0 ? '+1' : delta}) on arrow ${arrowId.slice(0, 12)}….`)
        return true
      },
      async setActiveProfile(profile) {
        if (actionLockRef.current) return false
        actionLockRef.current = true
        if (mountedRef.current) {
          setPending('set_active_profile')
          setNotice(null)
        }
        try {
          const res = await callV8('set_active_profile', { profile })
          const next = res?.active_profile || profile
          if (mountedRef.current) {
            setActiveProfileState(next)
            setNotice(`Switched Active Mode profile to ${next}.`)
          }
          if (rawState) await refresh()
          return true
        } catch (err) {
          if (mountedRef.current) setError(errorMessage(err))
          return false
        } finally {
          actionLockRef.current = false
          if (mountedRef.current) setPending(null)
        }
      },
      async reanalyzeVoice() {
        if (actionLockRef.current) return false
        actionLockRef.current = true
        if (mountedRef.current) {
          setPending('reanalyze_taste')
          setNotice(null)
        }
        try {
          const res = await callV8('reanalyze_taste', { manual: true })
          const words = res?.snapshot?.profile?.corpus?.word_count
          const docs = res?.snapshot?.profile?.corpus?.document_count
          const detail = Number.isFinite(words)
            ? ` (${docs || 0} doc(s), ${words} words)`
            : ''
          if (mountedRef.current) {
            setNotice(res.analyzed
              ? `Updated Author Taste Profile snapshot${detail}.`
              : `Author Taste Profile is already up to date${detail}.`)
          }
          if (rawState) await refresh()
          return true
        } catch (err) {
          if (mountedRef.current) setError(errorMessage(err))
          return false
        } finally {
          actionLockRef.current = false
          if (mountedRef.current) setPending(null)
        }
      },
      async voteCensus(prompt, option, voteType, bucket) {
        const arrow = await run('census_vote', async () => {
          const promptNode = await ensureCensusPromptNode(prompt, bucket)
          let optNode = bucket?.optionNodes?.[option.key] || null
          if (!optNode) {
            const optMeta = {
              census_id: GENESIS_CENSUS_ID,
              census_code: prompt.code,
              census_role: 'option',
              census_option_key: option.key,
              census_prompt_jcs_id: prompt.id,
            }
            optNode = await callV8('create_document', {
              text: option.text,
              kind: 'block',
              visibility: censusPromptVisibility(prompt),
              meta: optMeta,
              local_meta: optMeta,
            })
          }
          return callV8('create_arrow', {
            source_id: promptNode.id,
            target_id: optNode.id,
            role: 'preference',
            type: voteType,
            rationale: `Genesis Census ${prompt.code} option ${option.key.toUpperCase()}`,
          })
        })
        if (!arrow) return false
        setNotice(`Recorded ${voteType} on ${prompt.code} Option ${option.key.toUpperCase()}.`)
        return true
      },
      async stateCensus(prompt, text, bucket) {
        const trimmed = text.trim()
        if (!trimmed) return false
        const answer = await run('census_state', async () => {
          const promptNode = await ensureCensusPromptNode(prompt, bucket)
          const ansMeta = {
            census_id: GENESIS_CENSUS_ID,
            census_code: prompt.code,
            census_role: 'answer',
            census_prompt_jcs_id: prompt.id,
          }
          const created = await callV8('create_document', {
            text: trimmed,
            kind: 'block',
            visibility: censusPromptVisibility(prompt),
            meta: ansMeta,
            local_meta: ansMeta,
          })
          await callV8('create_arrow', {
            source_id: created.id,
            target_id: promptNode.id,
            role: 'causal',
            type: 'replies_to',
            rationale: `Genesis Census ${prompt.code} stated position`,
          })
          const prev = bucket?.answers?.[0]
          if (prev && prev.id !== created.id) {
            await callV8('create_arrow', {
              source_id: created.id,
              target_id: prev.id,
              role: 'associative',
              type: 'supersedes',
              rationale: `Updated position on ${prompt.code}`,
            })
          }
          return created
        })
        if (!answer) return false
        setNotice(`Saved stated position on ${prompt.code} (${prompt.topic}).`)
        return true
      },
      async forkCensus(prompt, text, bucket) {
        const trimmed = text.trim()
        if (!trimmed) return false
        const forked = await run('census_fork', async () => {
          const promptNode = await ensureCensusPromptNode(prompt, bucket)
          const forkMeta = {
            census_id: GENESIS_CENSUS_ID,
            census_code: prompt.code,
            census_role: 'fork',
            census_prompt_jcs_id: prompt.id,
          }
          const created = await callV8('create_document', {
            text: trimmed,
            kind: 'block',
            visibility: censusPromptVisibility(prompt),
            meta: forkMeta,
            local_meta: forkMeta,
          })
          await callV8('create_arrow', {
            source_id: created.id,
            target_id: promptNode.id,
            role: 'causal',
            type: 'forks_from',
            rationale: `Genesis Census ${prompt.code} prompt fork`,
          })
          return created
        })
        if (!forked) return false
        setNotice(`Forked Census prompt ${prompt.code}.`)
        return true
      },
      async openCensusEssay(prompt, bucket) {
        if (bucket?.essays?.length > 0) {
          const existing = bucket.essays[0]
          paletteStore?.openEssay(existing.id)
          if (typeof panelOptions.onOpenInPalette === 'function') {
            panelOptions.onOpenInPalette(existing.id)
          } else {
            openDocInDraft(existing.id)
          }
          setNotice(hasDraftBridge() || typeof panelOptions.onOpenInPalette === 'function'
            ? `Opened existing essay for ${prompt.code} in Draft.`
            : `Existing essay ${existing.id.slice(0, 12)}… found (enable @stet/dsh-draft to edit in Draft).`)
          return true
        }
        const created = await run('census_essay', async () => {
          const meta = {
            essay: true,
            pinned: true,
            title: `${prompt.code}: ${prompt.topic}`,
            census_id: GENESIS_CENSUS_ID,
            census_code: prompt.code,
            census_prompt_jcs_id: prompt.id,
          }
          const heading = `# ${prompt.topic}`
          const quote = `> ${prompt.prompt}`
          const doc = await callV8('create_document', {
            text: `${heading}\n\n${quote}`,
            kind: 'motif',
            visibility: censusPromptVisibility(prompt),
            meta: {
              census_id: GENESIS_CENSUS_ID,
              census_code: prompt.code,
              census_prompt_jcs_id: prompt.id,
            },
            local_meta: meta,
          })
          await callV8('save_essay_draft', {
            doc_id: doc.id,
            blocks: [
              { block_id: 'b_0', ordinal: 0, kind: 'heading', content: heading },
              { block_id: 'b_1', ordinal: 1, kind: 'paragraph', content: quote },
              { block_id: 'b_2', ordinal: 2, kind: 'paragraph', content: '' },
            ],
            local_meta: meta,
          })
          return doc
        })
        if (!created) return false
        paletteStore?.openEssay(created.id)
        if (typeof panelOptions.onOpenInPalette === 'function') panelOptions.onOpenInPalette(created.id)
        setNotice(`Created & opened essay for ${prompt.code} in the Essay Palette.`)
        return true
      },
      async saveDraft(nodeId, text) {
        const saved = await run('upsert_live_projection', () => callV8('upsert_live_projection', {
          doc_id: nodeId, block_id: COMPOSER_DRAFT_BLOCK, kind: 'paragraph', content: text,
        }))
        if (!saved) return false
        setNotice(`Saved the draft under ${nodeId.slice(0, 14)}… (head ${String(saved.head_hash || '').slice(0, 10)}).`)
        return true
      },
      async settleDraft(nodeId, text) {
        const outcome = await run('settle_live_projections', async () => {
          await callV8('upsert_live_projection', {
            doc_id: nodeId, block_id: COMPOSER_DRAFT_BLOCK, kind: 'paragraph', content: text,
          })
          return callV8('settle_live_projections', {
            doc_id: nodeId, block_ids: [COMPOSER_DRAFT_BLOCK],
          })
        })
        if (!outcome) return false
        composer.close()
        const minted = settledNodeIds(outcome)
        setNotice(minted.length === 0
          ? 'Nothing to settle: that node has no live draft.'
          : `Settled ${minted.length} block${minted.length === 1 ? '' : 's'} into immutable node${minted.length === 1 ? '' : 's'} ${minted.map((id) => id.slice(0, 14) + '…').join(', ')}.`)
        return true
      },
      async settle(nodeId, blockIds, options = {}) {
        const outcome = await run('settle_live_projections', () => callV8('settle_live_projections', {
          doc_id: nodeId, block_ids: blockIds,
        }))
        if (!outcome) return false
        if (options.closeComposer) composer.close()
        const minted = settledNodeIds(outcome)
        setNotice(minted.length === 0
          ? 'Nothing to settle: that node has no live draft.'
          : `Settled ${minted.length} block${minted.length === 1 ? '' : 's'} into immutable node${minted.length === 1 ? '' : 's'} ${minted.map((id) => id.slice(0, 14) + '…').join(', ')}.`)
        return true
      },
      async discard(nodeId, blockId) {
        const gone = await run('delete_live_projection', () => callV8('delete_live_projection', {
          doc_id: nodeId, block_id: blockId,
        }))
        if (!gone) return false
        if (blockId === COMPOSER_DRAFT_BLOCK) composer.close()
        setNotice(gone.deleted ? `Discarded draft ${blockId}.` : `Draft ${blockId} was already gone.`)
        return true
      },
    }), [run, callV8, composer, ensureCensusPromptNode, rawState, refresh])

    const handleRefreshClick = useCallback(() => {
      if (activeTab === 'memome') {
        setMemomeRefreshNonce((n) => n + 1)
        if (rawState) void refresh()
      } else {
        void refresh()
      }
    }, [activeTab, rawState, refresh])

    if (activeTab !== 'memome' && loading && !rawState) {
      return h('div', { className: 'stet-v8-shell', 'data-stet-v8-field': '', 'data-stet-v8-loading': '' },
        h('style', null, FIELD_CSS), 'Loading the v8 Field…')
    }
    const busy = pending !== null

    return h('main', { className: 'stet-v8-shell', 'data-stet-v8-field': '' },
      h('style', null, FIELD_CSS),
      h('header', { className: 'stet-v8-head' },
        h('h1', { className: 'stet-v8-title' }, 'Stet'),
        h('span', { className: 'stet-v8-sub' }, 'Memome · Radial Hasse · immutable nodes & traced provenance'),
        h('select', {
          className: 'stet-v8-select',
          'aria-label': 'Active Mode profile',
          'data-stet-v8-console-active-profile': '',
          value: normalizedState?.active_profile || activeProfile || 'summoned',
          disabled: loading || busy,
          onChange: (ev) => { void actions.setActiveProfile(ev.target.value) },
        }, ACTIVE_MODE_PROFILES.map((opt) => h('option', { key: opt.value, value: opt.value }, `Mode: ${opt.label}`))),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn',
          'data-stet-v8-reanalyze-taste': '',
          disabled: loading || busy,
          onClick: () => { void actions.reanalyzeVoice() },
        }, pending === 'reanalyze_taste' ? 'Analyzing voice…' : 'Reanalyze Voice'),
        h('button', { type: 'button', className: 'stet-v8-btn', onClick: handleRefreshClick, disabled: loading || busy },
          loading ? 'Refreshing…' : 'Refresh'),
        activeTab === 'field' ? h('button', {
          type: 'button', className: 'stet-v8-btn', 'aria-pressed': readerMode,
          onClick: () => setReaderMode((value) => !value),
        }, readerMode ? 'Reader Mode on' : 'Reader Mode') : null,
      ),

      // 4-Tab Console Bar
      h('nav', { className: 'stet-v8-tabs', role: 'tablist', 'aria-label': 'Stet v8 Console tabs' },
        [
          ['memome', 'Memome · Radial Hasse'],
          ['field', 'Field & Arrows'],
          ['census', 'Genesis Census'],
          ['credo', 'Credo & Wire'],
        ].map(([id, label]) => h('button', {
          key: id,
          type: 'button',
          role: 'tab',
          className: 'stet-v8-tab',
          'aria-selected': activeTab === id ? 'true' : 'false',
          'data-stet-v8-tab': id,
          onClick: () => setActiveTab(id),
        }, label))),

      error ? h('div', { className: 'stet-v8-error', role: 'alert' }, error) : null,
      notice ? h('div', { className: 'stet-v8-notice', role: 'status' }, notice) : null,

      // TAB 1 (Default): Memome · Radial Hasse
      activeTab === 'memome'
        ? h(RadialHasseMemome, {
          callV8,
          fieldState: normalizedState,
          refreshNonce: memomeRefreshNonce,
          onEnsureFieldState: refresh,
          onNotice: setNotice,
          onError: setError,
        })
        : null,

      // TAB 2: Field & Arrows
      activeTab === 'field' ? h(React.Fragment, null,
        h('div', { className: 'stet-v8-toolbar' },
          h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btnSm' + (showDshTurns ? ' stet-v8-btnPrimary' : ''),
            'aria-pressed': showDshTurns ? 'true' : 'false',
            'data-stet-v8-toggle-dsh': '',
            disabled: loading,
            onClick: handleToggleDshTurns,
          }, showDshTurns ? `Hide DSH turns (${dshTurnCount})` : `Show DSH turns (${dshTurnCount})`),
          burstCount > 0 ? h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btnSm' + (showBursts ? ' stet-v8-btnPrimary' : ''),
            'aria-pressed': showBursts ? 'true' : 'false',
            'data-stet-v8-toggle-bursts': '',
            disabled: loading,
            onClick: handleToggleBursts,
          }, showBursts ? `Hide bursts (${burstCount})` : `Show bursts (${burstCount})`) : null,
          [
            ['all', 'All'],
            ['essay', 'Essays'],
            ['block', 'Blocks'],
            ['meme', '#Memes'],
          ].map(([k, lbl]) => h('button', {
            key: k,
            type: 'button',
            className: 'stet-v8-btn stet-v8-btnSm' + (fieldKindFilter === k ? ' stet-v8-btnPrimary' : ''),
            'data-stet-v8-kind-filter': k,
            onClick: () => setFieldKindFilter(k),
          }, lbl)),
          h('input', {
            type: 'search',
            className: 'stet-v8-select',
            style: { minWidth: '170px' },
            'aria-label': 'Filter field nodes',
            'data-stet-v8-field-search': '',
            placeholder: 'Filter nodes…',
            value: fieldQuery,
            onChange: (ev) => setFieldQuery(ev.target.value),
          }),
          h('span', { style: { fontSize: '12px', opacity: 0.72 } },
            consoleCounts?.truncated_nodes
              ? `${filteredState?.nodes.length || 0} loaded of ${consoleCounts.total_matching_nodes} node(s) · ${filteredState?.arrows.length || 0} arrow(s)`
              : `${filteredState?.nodes.length || 0} visible node(s) · ${filteredState?.arrows.length || 0} arrow(s)`),
        ),
        readerMode ? null : h('form', {
          className: 'stet-v8-newDoc',
          onSubmit: (event) => { event.preventDefault(); void actions.createDocument(newDocText) },
        },
        h('input', {
          className: 'stet-v8-newDocInput',
          type: 'text',
          'aria-label': 'New document text',
          'data-stet-v8-new-document': '',
          placeholder: 'New claim or document: title or opening block…',
          value: newDocText,
          disabled: busy,
          onChange: (event) => setNewDocText(event.target.value),
        }),
        h('button', {
          type: 'submit', className: 'stet-v8-btn stet-v8-btnPrimary',
          disabled: busy || newDocText.trim() === '',
        }, pending === 'create_document' ? 'Creating…' : 'Create document')),

        view && view.roots.length === 0
          ? h('p', null, dshTurnCount > 0 && !showDshTurns
            ? `No crafted essays or claims yet (${dshTurnCount} imported DSH turn node(s) hidden). Create a document above or open the Essay Palette.`
            : 'No nodes yet. Create a document above; imported v7 posts and new v8 nodes appear here.')
          : (view && filteredRoots.length === 0
            ? h('p', { style: { fontSize: '12.5px', opacity: 0.72 } }, 'No nodes match the current filter.')
            : null),
        fieldView ? h('div', { className: 'stet-v8-thread' },
          visibleRoots.map((node) => h(FieldNode, {
            key: node.id,
            node,
            parentId: null,
            view: fieldView,
            state: filteredState,
            depth: 0,
            ancestors: new Set(),
            collapsed,
            toggleCollapse,
            expandedBodies,
            toggleBodyExpand,
            expandedKids,
            toggleKidsExpand,
            readerMode,
            composer,
            actions,
            pending,
          })),
          (remainingRoots > 0 || (consoleCounts?.truncated_nodes && consoleNodeLimit < CONSOLE_MAX_LIMIT))
            ? h('div', { className: 'stet-v8-actions', style: { marginTop: '10px' } },
              remainingRoots > 0 ? h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btnSm',
                'data-stet-v8-roots-show-more': '',
                onClick: () => setVisibleRootCount((c) => c + FIELD_ROOT_PAGE_SIZE),
              }, `Show more roots (${remainingRoots} remaining)`) : null,
              consoleCounts?.truncated_nodes && consoleNodeLimit < CONSOLE_MAX_LIMIT ? h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btnSm',
                'data-stet-v8-nodes-load-more-vault': '',
                disabled: loading || busy,
                onClick: handleLoadMoreVaultNodes,
              }, loading ? 'Loading…' : `Load more from vault (${Math.max(0, consoleCounts.total_matching_nodes - (filteredState?.nodes.length || 0))} unloaded)`) : null)
            : null) : null,
        filteredState ? h(ArrowsSection, {
          state: filteredState,
          readerMode,
          busy,
          actions,
          counts: consoleCounts,
          loading,
          onLoadMoreVaultArrows: consoleArrowLimit < CONSOLE_MAX_LIMIT ? handleLoadMoreVaultArrows : null,
        }) : null,
      ) : null,

      // TAB 3: Genesis Census v1
      activeTab === 'census' && normalizedState
        ? h(CensusTab, { state: normalizedState, busy, actions })
        : null,

      // TAB 3: Credo & .stet.jsonl Wire
      activeTab === 'credo' && normalizedState
        ? h(CredoWireTab, {
          state: normalizedState,
          busy,
          callV8,
          setError,
          setNotice,
        })
        : null,
    )
  }
}
