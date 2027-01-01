// Browser plugin factory for `@stet/dsh-draft`.
//
// Mounts the native per-session `Draft` tab inside DSH's right panel (`sidebarRight`), wires
// `DraftCoordinator` in the session header, and publishes `registerDraftBridge(openDoc)` so
// `@stet/dsh-console`'s "Open in Draft" button seamlessly opens documents here when both are
// installed.

import { createHeadModeStore, HEAD_MODE_V8 } from '../../../packages/ui-shared/src/head-mode.js'
import { registerDraftBridge } from '../../../packages/ui-shared/src/draft-bridge.js'
import { attachPromptTrace, getActiveComposer, mountV8EssayEditor } from './composer.js'
import {
  STET_BURST_MAP_TAB_ID,
  STET_BURST_MAP_TAB_KIND,
  STET_DRAFT_TAB_ID,
  STET_DRAFT_TAB_KIND,
  createV8Palette,
  makeDraftTabKey,
} from './v8-palette.js'

export function createDraftPlugin(React, runtimeOptions = {}) {
  const headMode = createHeadModeStore({ config: { v8Field: true } })
  headMode.set(HEAD_MODE_V8)

  const v8Palette = createV8Palette(React, {
    mountEditor: mountV8EssayEditor,
    attachPromptTrace,
    resolveReactDom: runtimeOptions.resolveReactDom,
    createPortal: runtimeOptions.createPortal,
  })

  const plugin = {
    inject: ['slots'],
    apply(ctx, config) {
      headMode.configure(config ?? { v8Field: true })
      const readService = (targetCtx, name) => {
        if (!targetCtx) return undefined
        if (typeof targetCtx.get === 'function') return targetCtx.get(name)
        return targetCtx[name]
      }
      const slots = readService(ctx, 'slots')
      const layout = readService(ctx, 'layout')
      const sidebarRight = readService(ctx, 'sidebarRight')
      const sidebarRightTabs = readService(ctx, 'sidebarRightTabs')
      if (!slots || typeof slots.inject !== 'function') return

      const legacyDisposers = []
      let nativeRegistered = false

      const disposeLegacyPortals = () => {
        while (legacyDisposers.length > 0) {
          const fn = legacyDisposers.pop()
          try { if (typeof fn === 'function') fn() } catch { /* ignore */ }
        }
      }

      const mountNativeSidebarRight = (srCtx, sr, srTabs) => {
        if (nativeRegistered || !sr || !srTabs || typeof srTabs.register !== 'function') return false
        nativeRegistered = true
        disposeLegacyPortals()
        const srLayout = readService(srCtx, 'layout') || layout
        const srSlots = readService(srCtx, 'slots') || slots

        const registerEffect = (fn, label) => {
          if (typeof srCtx?.effect === 'function') srCtx.effect(fn, label)
          else if (typeof ctx.effect === 'function') ctx.effect(fn, label)
          else fn()
        }

        registerEffect(() => srTabs.register({
          id: STET_DRAFT_TAB_ID,
          kind: STET_DRAFT_TAB_KIND,
          multiple: true,
          priority: 'extension',
          keepMounted: true,
          title: () => 'Draft',
          guide: [{
            id: 'draft',
            order: 5,
            title: () => 'New draft',
            description: () => 'Fresh traced Markdown scratchpad for this thread',
            icon: v8Palette.DraftTabIcon,
          }],
        }), 'stet-draft: sidebarRight draft tab type')

        registerEffect(() => srTabs.register({
          id: STET_BURST_MAP_TAB_ID,
          kind: STET_BURST_MAP_TAB_KIND,
          multiple: false,
          priority: 'extension',
          keepMounted: true,
          title: () => 'Meme Graph',
          guide: [{
            id: 'burst-map',
            order: 6,
            title: () => 'Meme Graph',
            description: () => 'Semantic #meme graph from kept text, ghost cuts, and supersedes chains',
            icon: v8Palette.BurstMapTabIcon,
          }],
        }), 'stet-draft: sidebarRight burst-map tab type')

        if (typeof sr.registerCloseHandler === 'function') {
          registerEffect(() => sr.registerCloseHandler(STET_DRAFT_TAB_KIND, (sessionId, tab) => {
            v8Palette.handleDraftTabClosed({ sessionId, tab, sidebarRight: sr })
          }), 'stet-draft: sidebarRight draft close handler')
        }

        srSlots.inject('sidebar.right.pane.tab', () => srSlots.register({
          name: 'sidebar.right.pane.tab',
          key: STET_DRAFT_TAB_ID,
        }, v8Palette.DraftTabBody))

        srSlots.inject('sidebar.right.pane.tab.title', () => srSlots.register({
          name: 'sidebar.right.pane.tab.title',
          key: STET_DRAFT_TAB_ID,
        }, v8Palette.DraftTabTitle))

        srSlots.inject('sidebar.right.pane.tab', () => srSlots.register({
          name: 'sidebar.right.pane.tab',
          key: STET_BURST_MAP_TAB_ID,
        }, v8Palette.BurstMapTabBody))

        srSlots.inject('sidebar.right.pane.tab.title', () => srSlots.register({
          name: 'sidebar.right.pane.tab.title',
          key: STET_BURST_MAP_TAB_ID,
        }, v8Palette.BurstMapTabTitle))

        const DraftCoordinator = v8Palette.createDraftSessionCoordinator({
          sidebarRight: sr,
          headMode,
        })
        srSlots.inject('conversation.session.header.actions', () => srSlots.register({
          name: 'conversation.session.header.actions',
          id: 'stet-draft-coordinator',
        }, DraftCoordinator))

        const openDraftDoc = (docId) => {
          if (typeof docId !== 'string' || !docId) return
          v8Palette.paletteStore.openEssay(docId)
          const targetSessionId = sr.mounted?.getSnapshot?.()
            || v8Palette.paletteStore.getLastActiveSessionId?.()
            || null
          if (targetSessionId) {
            if (srLayout && typeof srLayout.selectPanel === 'function') {
              try { srLayout.selectPanel(null) } catch { /* ignore */ }
            }
            const existingTabs = typeof sr.tabsIn === 'function' ? (sr.tabsIn(targetSessionId) || []) : []
            const matchingTab = existingTabs.find(
              (t) => t && t.kind === STET_DRAFT_TAB_KIND
                && v8Palette.paletteStore.getTabDocId(makeDraftTabKey(targetSessionId, t)) === docId,
            )
            if (matchingTab) {
              try {
                if (typeof sr.isExpanded === 'function' && !sr.isExpanded()) sr.toggleExpanded?.()
                sr.focus?.(matchingTab.id)
              } catch { /* ignore */ }
              return
            }
            try {
              sr.openTabIn?.(targetSessionId, STET_DRAFT_TAB_KIND, { params: { docId } })
            } catch { /* ignore */ }
          }
        }

        const openBurstMapPanel = ({ sessionId, docId } = {}) => {
          const targetSessionId = (typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : null)
            || sr.mounted?.getSnapshot?.()
            || v8Palette.paletteStore.getLastActiveSessionId?.()
            || null
          if (docId && targetSessionId) {
            v8Palette.paletteStore.bindSession(targetSessionId, docId)
          }
          if (!targetSessionId) return
          if (srLayout && typeof srLayout.selectPanel === 'function') {
            try { srLayout.selectPanel(null) } catch { /* ignore */ }
          }
          const existingTabs = typeof sr.tabsIn === 'function' ? (sr.tabsIn(targetSessionId) || []) : []
          const existingMapTab = existingTabs.find((t) => t && t.kind === STET_BURST_MAP_TAB_KIND)
          if (existingMapTab) {
            try {
              if (typeof sr.isExpanded === 'function' && !sr.isExpanded()) sr.toggleExpanded?.()
              sr.focus?.(existingMapTab.id)
            } catch { /* ignore */ }
            return
          }
          const soleGuide = existingTabs.length === 1 && existingTabs[0]?.kind === 'guide' ? existingTabs[0] : null
          try {
            if (typeof sr.openTabIn === 'function') {
              sr.openTabIn(targetSessionId, STET_BURST_MAP_TAB_KIND, {
                preferNewPane: true,
                ...(soleGuide ? { replaceTab: soleGuide.id } : {}),
                ...(docId ? { params: { docId } } : {}),
              })
            } else {
              sr.openTab?.(STET_BURST_MAP_TAB_KIND, {
                preferNewPane: true,
                ...(soleGuide ? { replaceTab: soleGuide.id } : {}),
                ...(docId ? { params: { docId } } : {}),
              })
            }
          } catch { /* ignore */ }
        }

        registerEffect(() => v8Palette.setOpenBurstMapHandler(openBurstMapPanel), 'stet-draft: burst-map panel opener')
        registerEffect(() => v8Palette.setOpenDraftDocHandler(openDraftDoc), 'stet-draft: draft doc opener')
        registerEffect(() => registerDraftBridge(openDraftDoc), 'stet-draft: cross-plugin draft bridge')
        return true
      }

      if (sidebarRight && sidebarRightTabs && typeof sidebarRightTabs.register === 'function') {
        mountNativeSidebarRight(ctx, sidebarRight, sidebarRightTabs)
        return
      }

      if (typeof ctx.inject === 'function') {
        ctx.inject(['sidebarRight', 'sidebarRightTabs'], (srCtx) => {
          const sr = typeof srCtx.get === 'function' ? srCtx.get('sidebarRight') : srCtx.sidebarRight
          const srTabs = typeof srCtx.get === 'function' ? srCtx.get('sidebarRightTabs') : srCtx.sidebarRightTabs
          mountNativeSidebarRight(srCtx, sr, srTabs)
        })
      }

      if (!nativeRegistered) {
        legacyDisposers.push(slots.inject('conversation.chat.aside', () => slots.register({
          name: 'conversation.chat.aside',
          priority: 95,
        }, v8Palette.WorkbenchPortalAnchor)))
        legacyDisposers.push(slots.inject('conversation.input.overlay', () => slots.register({
          name: 'conversation.input.overlay',
          id: 'stet-v8-workbench-overlay',
          order: 3,
        }, v8Palette.WorkbenchPortalAnchor)))
        const V8OnlyLeft = v8Palette.createInputLeftSlot({ headMode, LegacyEssayButton: null })
        legacyDisposers.push(slots.inject('conversation.input.left', () => slots.register({
          name: 'conversation.input.left',
          id: 'stet-essay',
          order: 1,
        }, V8OnlyLeft)))
        const disposeBridge = registerDraftBridge((docId) => {
          v8Palette.paletteStore.openEssay(docId)
        })
        legacyDisposers.push(disposeBridge)
        if (typeof ctx.effect === 'function') {
          ctx.effect(() => disposeLegacyPortals, 'stet-draft: legacy portals')
        }
      }
    },
  }

  plugin.__test = {
    headMode,
    paletteStore: v8Palette.paletteStore,
    EssayWorkbench: v8Palette.EssayWorkbench,
    getActiveComposer,
    v8Palette,
  }
  return plugin
}
