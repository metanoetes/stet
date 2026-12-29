// Global singleton floating speech-bubble popover for Stet CJK phrases & characters.
//
// Shared across every Stet surface (Console React views, CodeMirror 6 Draft editor,
// DSH Chat messages, and `stet serve`). Opening any phrase closes the previous one,
// tracks anchor geometry on scroll/resize/ResizeObserver, supports click & CM6 hover
// modes, triggers optional on-click Tier 3 LLM gloss fallback (never on passive hover),
// and lets the user Pin or Clear cached AI glosses or toggle Pinyin / Tone colors inline.

import { getSharedCjkClient, toneOf } from './cjk-client.js'
import { ensureCjkStyles } from './cjk-styles.js'

const GAP = 8
const TOP_MARGIN = 6
const HOVER_CLOSE_MS = 220

function provenanceLabel(source, model) {
  if (source === 'personal') return 'personal (pinned)'
  if (source === 'classical-override') return 'classical (curated)'
  if (source === 'CC-CEDICT') return 'CC-CEDICT'
  if (source === 'llm') return model ? `AI · ${model}` : 'AI (cached)'
  return ''
}

export function createCjkPopoverController({ doc = null, win = null, client = null } = {}) {
  const getDoc = () => doc || (typeof document !== 'undefined' ? document : null)
  const getWin = () => win || (typeof window !== 'undefined' ? window : null)
  const getClient = () => client || getSharedCjkClient()

  let state = null
  let popEl = null
  let resizeObserver = null
  let hoverCloseTimer = null
  let cleanupListeners = null

  function clearHoverClose() {
    if (hoverCloseTimer !== null) {
      clearTimeout(hoverCloseTimer)
      hoverCloseTimer = null
    }
  }

  function clearSelectionClass() {
    if (!state?.anchor) return
    try {
      state.anchor.classList?.remove('stet-cjk-word--selected', 'stet-cjk-cm-word--selected')
    } catch { /* ignore */ }
  }

  function close() {
    clearHoverClose()
    clearSelectionClass()
    if (cleanupListeners) {
      cleanupListeners()
      cleanupListeners = null
    }
    if (resizeObserver) {
      try { resizeObserver.disconnect() } catch { /* ignore */ }
      resizeObserver = null
    }
    if (popEl && popEl.parentNode) {
      popEl.parentNode.removeChild(popEl)
    }
    popEl = null
    state = null
  }

  function scheduleHoverClose() {
    if (!state || state.mode !== 'hover') return
    clearHoverClose()
    hoverCloseTimer = setTimeout(() => {
      hoverCloseTimer = null
      if (state && state.mode === 'hover') close()
    }, HOVER_CLOSE_MS)
  }

  function reposition() {
    if (!state || !popEl || !state.anchor) return
    const d = getDoc()
    if (!d) return
    if (state.anchor.isConnected === false) {
      close()
      return
    }
    const a = state.anchor.getBoundingClientRect()
    const w = popEl.offsetWidth || 220
    const h = popEl.offsetHeight || 96
    const vw = d.documentElement?.clientWidth || getWin()?.innerWidth || 1024

    const placement = (a.top - TOP_MARGIN >= h + GAP) ? 'above' : 'below'
    const center = a.left + a.width / 2
    const margin = 8
    const maxLeft = Math.max(margin, vw - w - margin)
    const left = Math.max(margin, Math.min(center - w / 2, maxLeft))
    const arrowX = Math.max(14, Math.min(center - left, w - 14))
    const top = placement === 'above' ? a.top - h - GAP : a.bottom + GAP

    popEl.dataset.placement = placement
    popEl.style.top = `${Math.round(top)}px`
    popEl.style.left = `${Math.round(left)}px`
    popEl.style.setProperty('--stet-cjk-arrow-x', `${Math.round(arrowX)}px`)
  }

  function renderBody() {
    const d = getDoc()
    if (!d || !popEl || !state) return
    const c = getClient()
    const prefs = c.getPrefs()
    const { span } = state
    const runes = Array.from(span.word || '')
    const isCompound = runes.length > 1
    const charPy = Array.isArray(span.charPinyin) ? span.charPinyin : []

    popEl.innerHTML = ''
    popEl.setAttribute('aria-label', `Gloss for ${span.word}`)

    const showWordHeader = isCompound || Boolean(span.gloss) || state.loadingFallback || Boolean(state.fallbackNote)
    if (showWordHeader) {
      const wordSec = d.createElement('div')
      wordSec.className = 'stet-cjk-pop-word'

      const head = d.createElement('div')
      head.className = 'stet-cjk-pop-head'
      const hanzi = d.createElement('span')
      hanzi.className = 'stet-cjk-pop-hanzi'
      hanzi.textContent = span.word
      head.appendChild(hanzi)

      if (span.pinyin) {
        const py = d.createElement('span')
        py.className = 'stet-cjk-pop-py'
        const sylls = String(span.pinyin).trim().split(/\s+/).filter(Boolean)
        sylls.forEach((syll, idx) => {
          if (idx > 0) py.appendChild(d.createTextNode(' '))
          const t = toneOf(syll)
          const tok = d.createElement('span')
          if (t && t >= 1 && t <= 4) tok.className = `stet-cjk-tone-${t}`
          tok.textContent = syll
          py.appendChild(tok)
        })
        head.appendChild(py)
      }
      wordSec.appendChild(head)

      const glossDiv = d.createElement('div')
      if (state.loadingFallback) {
        glossDiv.className = 'stet-cjk-pop-muted'
        glossDiv.textContent = 'Looking up gloss via compile model…'
      } else if (span.gloss) {
        glossDiv.className = 'stet-cjk-pop-gloss'
        glossDiv.textContent = span.gloss
      } else if (state.fallbackNote) {
        glossDiv.className = 'stet-cjk-pop-muted'
        glossDiv.textContent = state.fallbackNote
      } else if (isCompound) {
        glossDiv.className = 'stet-cjk-pop-muted'
        glossDiv.textContent = 'No offline phrase gloss'
      }
      if (glossDiv.textContent) wordSec.appendChild(glossDiv)

      const provRow = d.createElement('div')
      provRow.className = 'stet-cjk-pop-provRow'

      const provText = provenanceLabel(span.source, span.model)
      const provEl = d.createElement('span')
      provEl.className = 'stet-cjk-pop-prov' + (span.source === 'llm' ? ' stet-cjk-pop-prov--llm' : '')
      provEl.textContent = provText
      provRow.appendChild(provEl)

      const actions = d.createElement('div')
      actions.className = 'stet-cjk-pop-actions'

      // Offer on-demand AI lookup when missing gloss (especially in hover mode or if llmFallback was off)
      if (!span.gloss && !state.loadingFallback) {
        const askBtn = d.createElement('button')
        askBtn.type = 'button'
        askBtn.className = 'stet-cjk-pop-btn'
        askBtn.textContent = 'Ask AI'
        askBtn.dataset.stetCjkAction = 'ask-ai'
        askBtn.addEventListener('click', (ev) => {
          ev.stopPropagation()
          if (state) state.mode = 'click'
          void triggerFallback(false)
        })
        actions.appendChild(askBtn)
      }

      // If AI gloss is shown, allow Pin (promote to Tier 1) or Retry / Clear (evict Tier 3)
      if (span.source === 'llm' && span.gloss && !state.loadingFallback) {
        const pinBtn = d.createElement('button')
        pinBtn.type = 'button'
        pinBtn.className = 'stet-cjk-pop-btn'
        pinBtn.textContent = 'Pin'
        pinBtn.title = 'Promote this gloss into personal offline overrides'
        pinBtn.dataset.stetCjkAction = 'pin'
        pinBtn.addEventListener('click', async (ev) => {
          ev.stopPropagation()
          if (!state) return
          const res = await c.pinOverride({
            word: state.span.word,
            pinyin: state.span.pinyin || '',
            gloss: state.span.gloss,
          })
          if (res.ok && state) {
            state.span = { ...state.span, source: 'personal', model: null }
            renderBody()
            reposition()
          }
        })
        actions.appendChild(pinBtn)

        const retryBtn = d.createElement('button')
        retryBtn.type = 'button'
        retryBtn.className = 'stet-cjk-pop-btn'
        retryBtn.textContent = 'Retry'
        retryBtn.dataset.stetCjkAction = 'retry'
        retryBtn.addEventListener('click', (ev) => {
          ev.stopPropagation()
          void triggerFallback(true)
        })
        actions.appendChild(retryBtn)

        const clearBtn = d.createElement('button')
        clearBtn.type = 'button'
        clearBtn.className = 'stet-cjk-pop-btn'
        clearBtn.textContent = 'Clear'
        clearBtn.title = 'Remove cached AI gloss'
        clearBtn.dataset.stetCjkAction = 'clear'
        clearBtn.addEventListener('click', async (ev) => {
          ev.stopPropagation()
          if (!state) return
          await c.clearFallback(state.span.word, 'llm')
          if (state) {
            state.span = { ...state.span, gloss: null, source: 'char', model: null }
            state.fallbackNote = 'Cleared cached AI gloss'
            renderBody()
            reposition()
          }
        })
        actions.appendChild(clearBtn)
      }

      if (provText || actions.childNodes.length > 0) {
        provRow.appendChild(actions)
        wordSec.appendChild(provRow)
      }
      popEl.appendChild(wordSec)
    }

    // Per-character breakdown section (matching the-big-learn CharBreakdown)
    const charsSec = d.createElement('div')
    charsSec.className = 'stet-cjk-pop-chars'
    runes.forEach((ch, idx) => {
      const info = state.chars?.[ch] || c.getCharInfo(ch) || { pinyin: [], english: [] }
      const py = charPy[idx] || info.pinyin?.[0] || ''
      const tone = toneOf(py)

      const row = d.createElement('div')
      row.className = 'stet-cjk-pop-charRow'

      const head = d.createElement('div')
      head.className = 'stet-cjk-pop-charHead'
      const glyph = d.createElement('span')
      glyph.className = 'stet-cjk-pop-charGlyph'
      glyph.textContent = ch
      head.appendChild(glyph)

      if (py) {
        const pyEl = d.createElement('span')
        pyEl.className = 'stet-cjk-pop-py' + (tone && tone >= 1 && tone <= 4 ? ` stet-cjk-tone-${tone}` : '')
        pyEl.textContent = py
        head.appendChild(pyEl)
      }
      row.appendChild(head)

      const defEl = d.createElement('div')
      if (Array.isArray(info.english) && info.english.length > 0) {
        defEl.className = 'stet-cjk-pop-charDef'
        defEl.textContent = info.english.join('; ')
      } else {
        defEl.className = 'stet-cjk-pop-muted'
        defEl.textContent = 'no definition'
      }
      row.appendChild(defEl)
      charsSec.appendChild(row)
    })
    popEl.appendChild(charsSec)

    // Quiet inline preferences footer (Pinyin & Tone colors toggles, live everywhere)
    const foot = d.createElement('div')
    foot.className = 'stet-cjk-pop-foot'

    const leftBtns = d.createElement('div')
    leftBtns.className = 'stet-cjk-pop-actions'

    const pyToggle = d.createElement('button')
    pyToggle.type = 'button'
    pyToggle.className = 'stet-cjk-pop-btn'
    pyToggle.textContent = 'Pinyin'
    pyToggle.setAttribute('aria-pressed', prefs.pinyin ? 'true' : 'false')
    pyToggle.addEventListener('click', (ev) => {
      ev.stopPropagation()
      c.setPrefs({ pinyin: !c.getPrefs().pinyin })
      renderBody()
      reposition()
    })
    leftBtns.appendChild(pyToggle)

    const toneToggle = d.createElement('button')
    toneToggle.type = 'button'
    toneToggle.className = 'stet-cjk-pop-btn'
    toneToggle.textContent = 'Tones'
    toneToggle.setAttribute('aria-pressed', prefs.tones ? 'true' : 'false')
    toneToggle.addEventListener('click', (ev) => {
      ev.stopPropagation()
      c.setPrefs({ tones: !c.getPrefs().tones })
      renderBody()
      reposition()
    })
    leftBtns.appendChild(toneToggle)
    foot.appendChild(leftBtns)

    const closeBtn = d.createElement('button')
    closeBtn.type = 'button'
    closeBtn.className = 'stet-cjk-pop-btn'
    closeBtn.textContent = '×'
    closeBtn.setAttribute('aria-label', 'Close gloss')
    closeBtn.addEventListener('click', (ev) => {
      ev.stopPropagation()
      close()
    })
    foot.appendChild(closeBtn)

    popEl.appendChild(foot)
  }

  async function triggerFallback(force) {
    if (!state) return
    const targetWord = state.span.word
    const context = state.context || ''
    state.loadingFallback = true
    state.fallbackNote = null
    renderBody()
    reposition()

    const c = getClient()
    const res = await c.requestFallbackGloss(targetWord, { context, force })
    if (!state || state.span.word !== targetWord) return

    state.loadingFallback = false
    if (res && res.available) {
      state.span = {
        ...state.span,
        pinyin: res.pinyin || state.span.pinyin,
        gloss: res.gloss,
        source: res.source || 'llm',
        model: res.model || null,
      }
      state.fallbackNote = null
    } else if (res?.reason === 'no_compile_model' || res?.reason === 'fallback_unconfigured') {
      state.fallbackNote = 'Configure compile model in Credo & Wire for AI fallback'
    } else {
      state.fallbackNote = res?.message || 'AI gloss unavailable'
    }
    renderBody()
    reposition()
  }

  function open({ anchor, span, chars = null, context = '', mode = 'click' }) {
    const d = getDoc()
    const w = getWin()
    if (!d || !d.body || !anchor || !span?.word) return

    clearHoverClose()
    if (state?.anchor === anchor && state?.span?.word === span.word) {
      // Clicking the already-open word in click mode toggles it closed; hover stays open.
      if (mode === 'click' && state.mode === 'click') {
        close()
        return
      }
      state.mode = mode
      return
    }

    close()
    ensureCjkStyles(d)

    const c = getClient()
    state = {
      anchor,
      span: { ...span },
      chars: chars || c.getCharsSnapshot(span.word),
      context,
      mode,
      loadingFallback: false,
      fallbackNote: null,
    }

    try {
      const selClass = anchor.classList?.contains('stet-cjk-cm-word')
        ? 'stet-cjk-cm-word--selected'
        : 'stet-cjk-word--selected'
      anchor.classList?.add(selClass)
    } catch { /* ignore */ }

    popEl = d.createElement('div')
    popEl.className = 'stet-cjk-popover'
    popEl.dataset.stetCjkPopover = ''
    popEl.setAttribute('role', 'note')
    popEl.setAttribute('aria-live', 'polite')

    popEl.addEventListener('mouseenter', () => { clearHoverClose() })
    popEl.addEventListener('mouseleave', () => { scheduleHoverClose() })
    popEl.addEventListener('mousedown', () => {
      if (state) state.mode = 'click'
    })

    d.body.appendChild(popEl)
    renderBody()
    reposition()

    const onKeyDown = (ev) => {
      if (ev.key === 'Escape') close()
    }
    const onPointerDown = (ev) => {
      const target = ev.target
      if (!target || typeof target.closest !== 'function') {
        close()
        return
      }
      if (target.closest('[data-stet-cjk-popover]')) return
      if (target.closest('.stet-cjk-word')) return
      close()
    }
    const onScrollOrResize = () => reposition()

    d.addEventListener('keydown', onKeyDown)
    d.addEventListener('pointerdown', onPointerDown, true)
    d.addEventListener('scroll', onScrollOrResize, true)
    w?.addEventListener?.('resize', onScrollOrResize)

    if (typeof ResizeObserver === 'function') {
      resizeObserver = new ResizeObserver(() => reposition())
      resizeObserver.observe(popEl)
    }

    cleanupListeners = () => {
      d.removeEventListener('keydown', onKeyDown)
      d.removeEventListener('pointerdown', onPointerDown, true)
      d.removeEventListener('scroll', onScrollOrResize, true)
      w?.removeEventListener?.('resize', onScrollOrResize)
    }

    // Automatic Tier 3 LLM fallback ONLY on explicit click (never on passive CM6 hover)
    // when the clicked phrase has no Tier 1/2/3 gloss and the user has llmFallback enabled.
    const runes = Array.from(span.word)
    const missingCharDef = runes.length === 1 && !((state.chars?.[runes[0]]?.english?.length) > 0)
    const needsFallback = !span.gloss && (runes.length > 1 || missingCharDef)
    if (mode === 'click' && needsFallback && c.getPrefs().llmFallback) {
      void triggerFallback(false)
    }
  }

  return {
    open,
    close,
    scheduleHoverClose,
    cancelHoverClose: clearHoverClose,
    isOpen: () => Boolean(state),
    getState: () => state,
  }
}

let sharedPopover = null

export function getSharedCjkPopover(options) {
  if (!sharedPopover) {
    sharedPopover = createCjkPopoverController(options)
  }
  return sharedPopover
}
