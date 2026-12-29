// Lightweight browser plugin factory for `@stet/dsh-console`.
//
// Zero CodeMirror, zero Automerge WASM. Registers the `Stet` sidebar navigation icon and main
// 4-tab Console panel (Memome Radial Hasse, Field & Arrows, Genesis Census v1, Credo & Wire).
// Bridges "Open in Draft" cleanly to `@stet/dsh-draft` via `@stet/ui-shared/draft-bridge` when
// `@stet/dsh-draft` is loaded.

import { openDocInDraft } from '../../../packages/ui-shared/src/draft-bridge.js'
import { createV8FieldPanel } from './v8-panel.js'

export const PANEL_ID = 'stet'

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

  const plugin = {
    inject: ['slots'],
    apply(ctx) {
      const slots = ctx && typeof ctx.get === 'function' ? ctx.get('slots') : ctx?.slots
      if (!slots || typeof slots.inject !== 'function') return null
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
      return { panelId: PANEL_ID }
    },
  }

  plugin.__test = {
    V8FieldPage,
    StetNavIcon,
    PANEL_ID,
  }
  return plugin
}
