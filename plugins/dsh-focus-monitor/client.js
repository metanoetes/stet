window.__ModuleLoader__.load({
  id: '@stet/dsh-focus-monitor',
  factory(require) {
    const React = require('react')
    const h = React.createElement
    const { useCallback, useEffect, useRef, useState } = React

    const API_PATH = '/api/focus-monitor'
    const MODE_STORAGE_KEY = 'dsh.focusMonitor.mode'
    const MODES = Object.freeze(['highlight_only', 'paused'])

    const HIGHLIGHT_DEBOUNCE_MS = 450
    const MIN_TEXT_CHARS = 12
    const MIN_EDIT_CHARS = 24
    const MAX_QUERY_CHARS = 1_200
    const DEDUP_HIGHLIGHT_MS = 90_000

    const ZERO_WIDTH_RE = /[\u200B-\u200D\uFEFF]/g
    const MULTISPACE_RE = /\s+/g

    function normalizeText(raw, maxLen = MAX_QUERY_CHARS) {
      if (typeof raw !== 'string') return ''
      const cleaned = raw.replace(ZERO_WIDTH_RE, '').replace(MULTISPACE_RE, ' ').trim()
      if (cleaned.length <= maxLen) return cleaned
      const sliced = cleaned.slice(0, maxLen)
      const lastSpace = sliced.lastIndexOf(' ')
      return (lastSpace > Math.floor(maxLen * 0.65) ? sliced.slice(0, lastSpace) : sliced).trim()
    }

    function fingerprint(surface, trigger, text) {
      const input = `${surface}\0${trigger}\0${text.toLowerCase()}`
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

    function asElement(node) {
      if (!node || typeof node !== 'object') return null
      if (node.nodeType === 1 && typeof node.closest === 'function') return node
      if (node.parentElement && typeof node.parentElement.closest === 'function') {
        return node.parentElement
      }
      return null
    }

    function isInsideHud(node) {
      const el = asElement(node)
      return Boolean(el && el.closest('[data-dsh-focus-monitor-hud]'))
    }

    /**
     * Classify which DSH attention surface owns a DOM node:
     * - `menu`: Sidebar navigation (`[data-slot="sidebar"]`, `[data-sidebar-scrollport]`, `nav`)
     *           and open popups/dropdowns (`[data-menu-popup]`, `[data-context-menu]`, `[role="menu"]`,
     *           `[data-stet-palette-more-menu]`, `[data-stet-palette-drawer]`)
     * - `composer`: Stet Essay Palette / CM6 (`[data-stet-workbench-host]`, `[data-stet-v8-workbench]`)
     * - `prompter`: Head Prompter (`[data-composer-input]`, `[data-slot="conversation.composer.bar"]`, `[data-composer-card]`)
     * - `reader`: Turn Readout (`[data-conversation-scroll]`, `[data-chat-flow]`, `[data-chat-turn]`)
     *             or Stet Console Reader Mode (`[data-stet-reader-mode]`, `[data-stet-field-reader]`)
     */
    const MENU_SURFACE_SELECTOR = [
      '[data-menu-popup]',
      '[data-context-menu]',
      '[role="menu"]',
      '[role="menubar"]',
      '[role="listbox"]',
      '[role="dialog"]',
      '[aria-modal="true"]',
      '[data-stet-palette-more-menu]',
      '[data-stet-palette-drawer]',
      '[class*="sidebarCol"]',
      '[data-slot="sidebar"]',
      '[data-slot^="sidebar."]',
      '[data-sidebar-scrollport]',
      '[data-sidebar-toggle]',
      '[data-sidebar-opener]',
      '[data-shell-leading]',
      '[data-session-panel]',
      '[data-slot^="conversation.session.header"]',
      'nav',
      '[role="navigation"]',
    ].join(', ')

    function classifyElementSurface(node) {
      const el = asElement(node)
      if (!el || isInsideHud(el)) return null
      if (el.closest(MENU_SURFACE_SELECTOR)) return 'menu'
      if (el.closest('[data-stet-workbench-host]') || el.closest('[data-stet-v8-workbench]')) return 'composer'
      if (
        el.closest('[data-composer-input]')
        || el.closest('[data-slot="conversation.composer.bar"]')
        || el.closest('[data-composer-card]')
      ) {
        return 'prompter'
      }
      if (
        el.closest('[data-chat-turn]')
        || el.closest('[data-chat-flow]')
        || el.closest('[data-stet-reader-mode]')
        || el.closest('[data-stet-field-reader]')
      ) {
        return 'reader'
      }
      if (el.closest('[data-conversation-scroll]') && !el.closest('[data-composer-seat]')) {
        return 'reader'
      }
      return null
    }

    function readStoredMode() {
      try {
        const raw = window.localStorage.getItem(MODE_STORAGE_KEY)
        if (raw && MODES.includes(raw)) return raw
      } catch {
        // ignore storage restrictions
      }
      return 'highlight_only'
    }

    function writeStoredMode(mode) {
      try {
        window.localStorage.setItem(MODE_STORAGE_KEY, mode)
      } catch {
        // ignore storage restrictions
      }
    }

    function scoreReadingBandOverlap(blockRect, viewportRect, hovered = false) {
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
      const bandOverlap = Math.max(
        0,
        Math.min(blockRect.bottom, bandBottom) - Math.max(blockRect.top, bandTop),
      )

      const bandCoverage = bandOverlap / Math.min(bh, bandHeight)
      const visibleFraction = visHeight / Math.min(bh, vh)
      const centerY = (visTop + visBottom) * 0.5
      const idealY = viewportRect.top + vh * 0.38
      const centerBonus = Math.max(0, 1 - Math.abs(centerY - idealY) / (vh * 0.65)) * 0.25

      return bandCoverage * 0.65 + visibleFraction * 0.20 + centerBonus + (hovered ? 0.35 : 0)
    }

    function readEditableContextText(el) {
      if (!el) return ''
      const tag = String(el.tagName || '').toUpperCase()
      const raw = (tag === 'TEXTAREA' || tag === 'INPUT')
        ? String(el.value || '')
        : String(el.textContent || '')
      return normalizeText(raw)
    }

    function readComposerContextText(workbenchEl) {
      if (!workbenchEl || typeof workbenchEl.querySelector !== 'function') return ''
      const activeLine = workbenchEl.querySelector('.cm-activeLine')
      const content = workbenchEl.querySelector('.cm-content')
      const activeText = activeLine ? normalizeText(activeLine.textContent || '') : ''
      if (activeText.length >= MIN_EDIT_CHARS) {
        // Include immediate sibling paragraphs for better meme context.
        const parts = []
        if (activeLine.previousElementSibling) {
          parts.push(activeLine.previousElementSibling.textContent || '')
        }
        parts.push(activeLine.textContent || '')
        if (activeLine.nextElementSibling) {
          parts.push(activeLine.nextElementSibling.textContent || '')
        }
        const combined = normalizeText(parts.join(' '))
        if (combined.length >= MIN_EDIT_CHARS) return combined
      }
      return content ? normalizeText(content.textContent || '') : ''
    }

    /**
     * Pick the single most prominent readable passage currently inside the DSH reader
     * viewport reading band (20%–65% height), boosted by pointer hover.
     */
    function pickBestReaderBlock(doc, hoveredNode) {
      if (!doc || typeof doc.querySelector !== 'function') return null
      const scroller = doc.querySelector('[data-conversation-scroll]')
        || doc.querySelector('[data-stet-reader-mode]')
      if (!scroller || typeof scroller.getBoundingClientRect !== 'function') return null
      const viewportRect = scroller.getBoundingClientRect()
      if (!viewportRect || viewportRect.bottom - viewportRect.top <= 0) return null

      const flowRoot = scroller.querySelector('[data-chat-flow]') || scroller
      let candidates = Array.from(flowRoot.querySelectorAll(
        '[data-chat-turn] p, [data-chat-turn] li, [data-chat-turn] blockquote, [data-chat-turn] h1, [data-chat-turn] h2, [data-chat-turn] h3, [data-chat-flow-kind] p, [data-chat-flow-kind] li, [data-chat-flow-kind] blockquote',
      ))
      if (candidates.length === 0) {
        candidates = Array.from(flowRoot.querySelectorAll('[data-chat-turn], [data-chat-flow-kind]'))
      }

      let best = null
      let bestScore = 0
      const hoveredEl = asElement(hoveredNode)

      for (const el of candidates) {
        if (isInsideHud(el) || el.closest('[data-composer-seat]')) continue
        if (typeof el.getBoundingClientRect !== 'function') continue
        const text = normalizeText(el.textContent || '')
        if (text.length < MIN_TEXT_CHARS) continue
        const rect = el.getBoundingClientRect()
        const hovered = Boolean(hoveredEl && (el === hoveredEl || el.contains(hoveredEl)))
        const score = scoreReadingBandOverlap(rect, viewportRect, hovered)
        if (score > bestScore) {
          bestScore = score
          best = { element: el, text, score }
        }
      }

      if (!best || bestScore < 0.25) return null
      return best
    }

    const RENAME_INPUT_LABEL_RE = /\b(rename|title|name)\b/i

    function getAttr(el, name) {
      if (!el) return ''
      if (typeof el.getAttribute === 'function') return String(el.getAttribute(name) || '')
      if (el.attributes && typeof el.attributes.get === 'function') return String(el.attributes.get(name) || '')
      return ''
    }

    function isRenameOrSingleLineInput(node) {
      const el = asElement(node)
      if (!el) return false
      const tag = String(el.tagName || '').toUpperCase()
      if (tag === 'INPUT' || el.closest('input')) return true
      if (el.closest('[data-rename], [data-title-editor], [data-session-title], [data-thread-title]')) {
        return true
      }
      const isEditable = tag === 'TEXTAREA'
        || getAttr(el, 'contenteditable') === 'true'
        || getAttr(el, 'role') === 'textbox'
      if (isEditable) {
        const hint = `${getAttr(el, 'aria-label')} ${getAttr(el, 'placeholder')} ${getAttr(el, 'name')}`
        if (RENAME_INPUT_LABEL_RE.test(hint)) return true
      }
      return false
    }

    function readActiveSelection(win) {
      if (!win || typeof win.getSelection !== 'function') return null
      const activeEl = win.document?.activeElement
      if (isRenameOrSingleLineInput(activeEl)) return null
      const sel = win.getSelection()
      if (!sel || sel.isCollapsed) return null
      if (isRenameOrSingleLineInput(sel.anchorNode) || isRenameOrSingleLineInput(sel.focusNode)) {
        return null
      }
      const text = normalizeText(typeof sel.toString === 'function' ? sel.toString() : '')
      if (text.length < MIN_TEXT_CHARS) return null
      const anchorSurface = classifyElementSurface(sel.anchorNode)
      const focusSurface = classifyElementSurface(sel.focusNode)
      if (anchorSurface === 'menu' || focusSurface === 'menu') return null
      const surface = anchorSurface || focusSurface
      if (!surface) return null
      return { surface, text }
    }

    async function postFocusApi(payload, fetchImpl = globalThis.fetch) {
      if (typeof fetchImpl !== 'function') return null
      const res = await fetchImpl(API_PATH, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
        credentials: 'same-origin',
        body: JSON.stringify(payload),
      })
      if (!res.ok) return null
      const data = await res.json().catch(() => null)
      return data && data.ok ? data.value : null
    }

    async function getFocusStatus(fetchImpl = globalThis.fetch) {
      if (typeof fetchImpl !== 'function') return null
      const res = await fetchImpl(API_PATH, {
        method: 'GET',
        headers: { Accept: 'application/json' },
        credentials: 'same-origin',
      })
      if (!res.ok) return null
      const data = await res.json().catch(() => null)
      return data && data.ok ? data.value : null
    }

    const SURFACE_META = {
      reader: { label: 'Reader', color: '#22c55e', icon: '👁' },
      prompter: { label: 'Prompter', color: '#3b82f6', icon: '⌘' },
      composer: { label: 'Composer', color: '#a855f7', icon: '✎' },
      menu: { label: 'Menu', color: '#eab308', icon: '☰' },
      idle: { label: 'Idle', color: '#94a3b8', icon: '○' },
    }

    const MODE_LABELS = {
      highlight_only: 'Highlights',
      paused: 'Paused',
    }

    const STYLE_TEXT = `
[data-dsh-focus-monitor-hud] {
  position: fixed;
  right: 16px;
  bottom: 14px;
  z-index: 45;
  font-family: var(--dsw-font-sans, system-ui, -apple-system, sans-serif);
  font-size: 12px;
  color: var(--dsw-alias-text-primary, #1f2937);
  pointer-events: auto;
  user-select: none;
}
.dshFocusMonitor-pill {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  padding: 5px 10px;
  border-radius: 999px;
  border: 1px solid var(--dsw-alias-border-l2, rgba(148, 163, 184, 0.35));
  background: color-mix(in srgb, var(--dsw-alias-bg-elevated, #ffffff) 92%, transparent);
  backdrop-filter: blur(8px);
  box-shadow: 0 2px 10px rgba(0, 0, 0, 0.08);
  cursor: pointer;
  color: inherit;
  font: inherit;
  line-height: 1.2;
  transition: border-color 140ms ease, transform 120ms ease;
}
.dshFocusMonitor-pill:hover {
  border-color: var(--dsw-alias-brand-primary, #3b82f6);
}
.dshFocusMonitor-pill[data-pulse='true'] {
  border-color: #22c55e;
  transform: translateY(-1px);
}
.dshFocusMonitor-dot {
  width: 7px;
  height: 7px;
  border-radius: 999px;
  flex: 0 0 auto;
}
.dshFocusMonitor-memeChip {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 1px 6px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--dsw-alias-brand-primary, #3b82f6) 14%, transparent);
  color: var(--dsw-alias-text-primary, #1f2937);
  max-width: 150px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 11px;
}
.dshFocusMonitor-panel {
  position: absolute;
  right: 0;
  bottom: 36px;
  width: 330px;
  max-height: 420px;
  overflow-y: auto;
  padding: 12px;
  border-radius: 12px;
  border: 1px solid var(--dsw-alias-border-l2, rgba(148, 163, 184, 0.35));
  background: var(--dsw-alias-bg-elevated, #ffffff);
  box-shadow: 0 12px 28px rgba(0, 0, 0, 0.16);
}
.dshFocusMonitor-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 8px;
  font-weight: 600;
}
.dshFocusMonitor-modes {
  display: flex;
  gap: 4px;
  margin-bottom: 10px;
}
.dshFocusMonitor-modeBtn {
  flex: 1 1 0;
  padding: 4px 6px;
  border-radius: 6px;
  border: 1px solid var(--dsw-alias-border-l2, rgba(148, 163, 184, 0.35));
  background: transparent;
  color: inherit;
  font-size: 11px;
  cursor: pointer;
}
.dshFocusMonitor-modeBtn[data-active='true'] {
  background: color-mix(in srgb, var(--dsw-alias-brand-primary, #3b82f6) 16%, transparent);
  border-color: var(--dsw-alias-brand-primary, #3b82f6);
  font-weight: 600;
}
.dshFocusMonitor-statusRow {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 8px;
  border-radius: 8px;
  background: color-mix(in srgb, var(--dsw-alias-bg-base, #f8fafc) 80%, transparent);
  font-size: 11px;
  margin-bottom: 10px;
  color: var(--dsw-alias-text-secondary, #64748b);
}
.dshFocusMonitor-event {
  padding: 7px 0;
  border-top: 1px solid var(--dsw-alias-border-l1, rgba(148, 163, 184, 0.2));
}
.dshFocusMonitor-eventHead {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  font-size: 11px;
  color: var(--dsw-alias-text-secondary, #64748b);
  margin-bottom: 3px;
}
.dshFocusMonitor-excerpt {
  font-size: 11.5px;
  line-height: 1.35;
  margin-bottom: 4px;
  color: var(--dsw-alias-text-primary, #1f2937);
}
.dshFocusMonitor-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}
.dshFocusMonitor-flushBtn {
  padding: 2px 7px;
  border-radius: 5px;
  border: 1px solid var(--dsw-alias-border-l2, rgba(148, 163, 184, 0.4));
  background: transparent;
  color: inherit;
  font-size: 11px;
  cursor: pointer;
}
`

    function FocusMonitorController() {
      const [mode, setMode] = useState(() => readStoredMode())
      const [open, setOpen] = useState(false)
      const [pulse, setPulse] = useState(false)
      const [recent, setRecent] = useState([])
      const [queueDepth, setQueueDepth] = useState(0)
      const [vaultReachable, setVaultReachable] = useState(null)
      const [flagRpcSupported, setFlagRpcSupported] = useState(null)
      const [lastBadge, setLastBadge] = useState('')

      const modeRef = useRef(mode)
      modeRef.current = mode

      const stateRef = useRef({
        selectionTimer: null,
        pulseTimer: null,
        seen: new Map(),
      })

      const applyResponse = useCallback((result) => {
        if (!result) return
        if (typeof result.queueDepth === 'number') setQueueDepth(result.queueDepth)
        if (result.flagRpcSupported !== undefined) setFlagRpcSupported(result.flagRpcSupported)
        if (result.skipped === 'vault_unavailable') {
          setVaultReachable(false)
          return
        }
        setVaultReachable(true)
        if (result.skipped) return

        const memes = Array.isArray(result.matchedMemes) ? result.matchedMemes : []
        if (memes.length > 0) {
          setLastBadge(`✦ #${memes[0].label}${memes.length > 1 ? ` +${memes.length - 1}` : ''}`)
          setPulse(true)
          clearTimeout(stateRef.current.pulseTimer)
          stateRef.current.pulseTimer = setTimeout(() => setPulse(false), 1_400)
        }
        if (memes.length > 0 || result.trigger === 'highlight') {
          setRecent((prev) => [result, ...prev].slice(0, 12))
        }
      }, [])

      const emitHighlight = useCallback(async ({ surface: s, text }) => {
        if (modeRef.current === 'paused') return
        const normalized = normalizeText(text)
        if (normalized.length < MIN_TEXT_CHARS) return

        const now = Date.now()
        const fp = fingerprint(s, 'highlight', normalized)
        const prevAt = stateRef.current.seen.get(fp)
        if (prevAt !== undefined && now - prevAt < DEDUP_HIGHLIGHT_MS) return
        stateRef.current.seen.set(fp, now)
        if (stateRef.current.seen.size > 160) {
          const oldest = stateRef.current.seen.keys().next().value
          if (oldest !== undefined) stateRef.current.seen.delete(oldest)
        }

        try {
          const result = await postFocusApi({
            action: 'attention',
            host: 'dsh',
            surface: s,
            trigger: 'highlight',
            text: normalized,
            dwellMs: 0,
          })
          applyResponse(result)
        } catch {
          // Focus telemetry always fails open and never interrupts DSH UX.
        }
      }, [applyResponse])

      useEffect(() => {
        if (typeof document === 'undefined' || typeof window === 'undefined') return undefined

        const st = stateRef.current

        const scheduleHighlightCheck = () => {
          clearTimeout(st.selectionTimer)
          st.selectionTimer = setTimeout(() => {
            if (modeRef.current === 'paused') return
            if (document.visibilityState === 'hidden') return
            const activeSel = readActiveSelection(window)
            if (!activeSel) return
            void emitHighlight({
              surface: activeSel.surface,
              text: activeSel.text,
            })
          }, HIGHLIGHT_DEBOUNCE_MS)
        }

        const onMouseUp = (ev) => {
          if (isInsideHud(ev.target)) return
          scheduleHighlightCheck()
        }

        const onKeyUp = (ev) => {
          if (isInsideHud(ev.target)) return
          if (ev.shiftKey || ev.key === 'Shift' || (ev.metaKey && String(ev.key).toLowerCase() === 'a')) {
            scheduleHighlightCheck()
          }
        }

        const onSelectionChange = () => {
          scheduleHighlightCheck()
        }

        document.addEventListener('mouseup', onMouseUp, { passive: true, capture: true })
        document.addEventListener('keyup', onKeyUp, { passive: true, capture: true })
        document.addEventListener('selectionchange', onSelectionChange, { passive: true })

        // Fetch initial host status (non-blocking)
        void getFocusStatus().then((status) => {
          if (!status) return
          setVaultReachable(Boolean(status.vaultReachable))
          setFlagRpcSupported(status.flagRpcSupported ?? null)
          setQueueDepth(Number(status.queueDepth || 0))
          if (Array.isArray(status.recentEvents) && status.recentEvents.length > 0) {
            setRecent(status.recentEvents.slice(0, 12))
          }
        }).catch(() => {})

        return () => {
          clearTimeout(st.selectionTimer)
          clearTimeout(st.pulseTimer)
          document.removeEventListener('mouseup', onMouseUp, true)
          document.removeEventListener('keyup', onKeyUp, true)
          document.removeEventListener('selectionchange', onSelectionChange)
        }
      }, [emitHighlight])

      const syncHostStatus = useCallback(async () => {
        try {
          const status = await getFocusStatus()
          if (!status) return
          setVaultReachable(Boolean(status.vaultReachable))
          setFlagRpcSupported(status.flagRpcSupported ?? null)
          setQueueDepth(Number(status.queueDepth || 0))
          if (Array.isArray(status.recentEvents) && status.recentEvents.length > 0) {
            setRecent(status.recentEvents.slice(0, 12))
          }
        } catch {
          // ignore transient status poll errors
        }
      }, [])

      useEffect(() => {
        if (open) void syncHostStatus()
      }, [open, syncHostStatus])
      const onSelectMode = (nextMode) => {
        setMode(nextMode)
        writeStoredMode(nextMode)
      }

      const onFlushQueue = async () => {
        const res = await postFocusApi({ action: 'flush' })
        if (res && typeof res.remaining === 'number') {
          setQueueDepth(res.remaining)
          if (res.flagRpcSupported !== undefined) setFlagRpcSupported(res.flagRpcSupported)
        }
      }

      const isPaused = mode === 'paused'
      const dotColor = isPaused ? '#94a3b8' : '#D4AF37'
      const pillLabel = isPaused ? 'Paused' : 'Highlights'

      return h(
        'div',
        { 'data-dsh-focus-monitor-hud': 'true' },
        open
          ? h(
            'div',
            { className: 'dshFocusMonitor-panel', role: 'dialog', 'aria-label': 'Highlight Monitor' },
            h(
              'div',
              { className: 'dshFocusMonitor-header' },
              h('span', null, 'Highlights → Memome'),
              h('span', { style: { fontSize: '11px', opacity: 0.7 } }, isPaused ? '○ Paused' : '✦ Active'),
            ),
            h(
              'div',
              { className: 'dshFocusMonitor-modes' },
              ...MODES.map((m) => h(
                'button',
                {
                  key: m,
                  type: 'button',
                  className: 'dshFocusMonitor-modeBtn',
                  'data-active': String(mode === m),
                  onClick: () => onSelectMode(m),
                },
                MODE_LABELS[m],
              )),
            ),
            h(
              'div',
              { className: 'dshFocusMonitor-statusRow' },
              h(
                'span',
                null,
                vaultReachable === false
                  ? 'Stet daemon unreachable'
                  : flagRpcSupported === true
                    ? 'Stet memome flags: live'
                    : queueDepth > 0
                      ? `Stet search live · ${queueDepth} flag${queueDepth === 1 ? '' : 's'} queued`
                      : 'Stet search live · ready to flag',
              ),
              queueDepth > 0
                ? h(
                  'button',
                  {
                    type: 'button',
                    className: 'dshFocusMonitor-flushBtn',
                    onClick: () => { void onFlushQueue() },
                  },
                  'Flush',
                )
                : null,
            ),
            recent.length === 0
              ? h(
                'div',
                { style: { fontSize: '11px', opacity: 0.7, padding: '6px 2px' } },
                'Highlight any passage in the Reader, Composer, or Prompter to plant promote flags on matched #memes in your memome.',
              )
              : recent.slice(0, 6).map((ev, idx) => h(
                'div',
                { key: `${ev.at || idx}-${idx}`, className: 'dshFocusMonitor-event' },
                h(
                  'div',
                  { className: 'dshFocusMonitor-eventHead' },
                  h(
                    'span',
                    null,
                    `${ev.trigger === 'highlight' ? '✦' : '•'} ${ev.surface} · ${ev.trigger}`,
                  ),
                  h(
                    'span',
                    null,
                    ev.appliedCount > 0
                      ? `${ev.appliedCount} flagged`
                      : ev.queuedCount > 0
                        ? `${ev.queuedCount} queued`
                        : 'no #meme hit',
                  ),
                ),
                ev.excerpt
                  ? h('div', { className: 'dshFocusMonitor-excerpt' }, ev.excerpt)
                  : null,
                Array.isArray(ev.matchedMemes) && ev.matchedMemes.length > 0
                  ? h(
                    'div',
                    { className: 'dshFocusMonitor-chips' },
                    ...ev.matchedMemes.slice(0, 4).map((m) => h(
                      'span',
                      {
                        key: m.id,
                        className: 'dshFocusMonitor-memeChip',
                        title: `species: ${(m.species || []).join(', ')} · strength ${m.strength}`,
                      },
                      `#${m.label}`,
                    )),
                  )
                  : null,
              )),
          )
          : null,
        h(
          'button',
          {
            type: 'button',
            className: 'dshFocusMonitor-pill',
            'data-pulse': String(pulse),
            'aria-expanded': String(open),
            title: 'Stet Highlight Monitor (highlight text to flag matched #memes in your memome)',
            onClick: () => setOpen((v) => !v),
          },
          h('span', { className: 'dshFocusMonitor-dot', style: { background: dotColor } }),
          h('span', null, pillLabel),
          lastBadge ? h('span', { className: 'dshFocusMonitor-memeChip' }, lastBadge) : null,
          queueDepth > 0
            ? h('span', { style: { fontSize: '10px', opacity: 0.7 } }, `· ${queueDepth}q`)
            : null,
        ),
      )
    }

    const plugin = {
      inject: ['slots'],
      apply(ctx) {
        ctx.effect(() => {
          const style = document.createElement('style')
          style.setAttribute('data-dsh-focus-monitor-style', '')
          style.textContent = STYLE_TEXT
          document.head.appendChild(style)
          return () => { style.remove() }
        }, 'focus-monitor: styles')

        ctx.slots.inject('conversation.input.overlay', () => ctx.slots.register({
          name: 'conversation.input.overlay',
          id: '@stet/dsh-focus-monitor:hud',
          order: 90,
        }, FocusMonitorController))
      },
    }

    plugin.__test = {
      API_PATH,
      MODE_STORAGE_KEY,
      MODES,
      normalizeText,
      fingerprint,
      classifyElementSurface,
      scoreReadingBandOverlap,
      pickBestReaderBlock,
      readActiveSelection,
      readEditableContextText,
      readComposerContextText,
    }

    return plugin
  },
})
