// Lightweight browser plugin factory for `@stet/dsh-console`.
//
// Zero CodeMirror, zero Automerge WASM. Exposes two entry points:
//   1. Left sidebar menu (`sidebar.panellist` -> `main`): opens the full 4-tab Stet Console
//      (Memome Radial Hasse, Field & Arrows, Genesis Census v1, Credo & Wire).
//   2. Thread right side panel (`sidebarRight` + `conversation.session.header.actions`): opens
//      a focused thread/prompt/draft breakdown and 1-2 hop context subgraph scoped strictly to the
//      active conversation thread.

import { openDocInDraft } from '../../../packages/ui-shared/src/draft-bridge.js'
import { createV8FieldPanel } from './v8-panel.js'
import {
  STET_THREAD_TAB_ID,
  STET_THREAD_TAB_KIND,
  createThreadSidebarSurface,
} from './v8-thread-panel.js'

export const PANEL_ID = 'stet'
export { STET_THREAD_TAB_ID, STET_THREAD_TAB_KIND }

export function createConsolePlugin(React, runtimeOptions = {}) {
  const h = React.createElement
  const onOpenInPalette = typeof runtimeOptions.onOpenInPalette === 'function'
    ? runtimeOptions.onOpenInPalette
    : (docId) => { openDocInDraft(docId) }

  const V8FieldPage = createV8FieldPanel(React, {
    paletteStore: runtimeOptions.paletteStore || null,
    onOpenInPalette,
  })

  function StetNavIcon({ size, active }) {
    const dimension = typeof size === 'number' && Number.isFinite(size) && size > 0 ? size : 16
    return h('svg', {
      width: dimension,
      height: dimension,
      viewBox: '0 0 24 24',
      fill: 'none',
      'aria-hidden': true,
      focusable: false,
    },
      h('rect', {
        x: 3.5, y: 4.5, width: 17, height: 15, rx: 3.5,
        stroke: 'currentColor', strokeWidth: active ? 1.6 : 1.4,
      }),
      h('path', {
        d: 'M7.5 9h9M7.5 12h9M7.5 15h4',
        stroke: 'currentColor', strokeWidth: active ? 1.6 : 1.4, strokeLinecap: 'round',
      }))
  }

  let registeredRightSurface = null

  const plugin = {
    inject: ['slots'],
    apply(ctx) {
      const has = (name) => ctx && typeof ctx.get === 'function' && ctx.get(name) !== undefined && ctx.get(name) !== null
      const slots = has('slots') ? ctx.get('slots') : ctx?.slots
      const layout = has('layout') ? ctx.get('layout') : ctx?.layout
      const sidebarRight = has('sidebarRight') ? ctx.get('sidebarRight') : ctx?.sidebarRight
      const sidebarRightTabs = has('sidebarRightTabs') ? ctx.get('sidebarRightTabs') : ctx?.sidebarRightTabs
      if (!slots || typeof slots.inject !== 'function') return null

      // Entry point #1: Left sidebar menu -> Full 4-tab Stet Console in main view.
      slots.inject('main', () => slots.register({
        name: 'main',
        key: PANEL_ID,
      }, V8FieldPage))
      slots.inject('sidebar.panellist', () => slots.register({
        name: 'sidebar.panellist',
        id: PANEL_ID,
        order: 60,
        label: 'Stet',
      }, StetNavIcon))

      // Entry point #2: Thread right side panel -> Scoped thread/prompt/draft breakdown & subgraph.
      let rightRegistered = false
      const mountRightPanelEntry = (srCtx, sr, srTabs) => {
        if (rightRegistered || !sr || !srTabs || typeof srTabs.register !== 'function') return false
        rightRegistered = true
        const srLayout = (srCtx && typeof srCtx.get === 'function' ? srCtx.get('layout') : srCtx?.layout) || layout
        const srSlots = (srCtx && typeof srCtx.get === 'function' ? srCtx.get('slots') : srCtx?.slots) || slots
        const surface = createThreadSidebarSurface(React, {
          layout: srLayout,
          sidebarRight: sr,
          fetchImpl: runtimeOptions.fetchImpl,
          callV8: runtimeOptions.callV8,
        })
        registeredRightSurface = surface

        const registerEffect = (fn, label) => {
          if (typeof srCtx?.effect === 'function') srCtx.effect(fn, label)
          else if (typeof ctx.effect === 'function') ctx.effect(fn, label)
          else fn()
        }

        registerEffect(() => srTabs.register({
          id: STET_THREAD_TAB_ID,
          kind: STET_THREAD_TAB_KIND,
          multiple: false,
          priority: 'extension',
          keepMounted: true,
          title: () => 'Stet',
          guide: [{
            id: 'stet-thread',
            order: 6,
            title: () => 'Stet subgraph',
            description: () => 'Thread, prompt & draft breakdown and context subgraph',
            icon: surface.SubgraphIcon,
          }],
        }), 'stet-console: sidebarRight thread subgraph tab type')

        srSlots.inject('sidebar.right.pane.tab', () => srSlots.register({
          name: 'sidebar.right.pane.tab',
          key: STET_THREAD_TAB_ID,
        }, surface.ThreadTabBody))

        srSlots.inject('sidebar.right.pane.tab.title', () => srSlots.register({
          name: 'sidebar.right.pane.tab.title',
          key: STET_THREAD_TAB_ID,
        }, surface.ThreadTabTitle))

        srSlots.inject('conversation.session.header.actions', () => srSlots.register({
          name: 'conversation.session.header.actions',
          id: 'stet-thread-subgraph-btn',
        }, surface.ThreadHeaderButton))

        return true
      }

      if (sidebarRight && sidebarRightTabs && typeof sidebarRightTabs.register === 'function') {
        mountRightPanelEntry(ctx, sidebarRight, sidebarRightTabs)
      } else if (typeof ctx.inject === 'function') {
        ctx.inject(['sidebarRight', 'sidebarRightTabs'], (srCtx) => {
          const sr = typeof srCtx.get === 'function' ? srCtx.get('sidebarRight') : srCtx.sidebarRight
          const srTabs = typeof srCtx.get === 'function' ? srCtx.get('sidebarRightTabs') : srCtx.sidebarRightTabs
          mountRightPanelEntry(srCtx, sr, srTabs)
        })
      }

      return { panelId: PANEL_ID, rightSidebarRegistered: rightRegistered }
    },
  }

  plugin.__test = {
    V8FieldPage,
    StetNavIcon,
    PANEL_ID,
    STET_THREAD_TAB_ID,
    STET_THREAD_TAB_KIND,
    getRightSurface: () => registeredRightSurface,
  }
  return plugin
}
