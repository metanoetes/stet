// CodeMirror 6 native CJK ViewPlugin: inline Decoration.mark ruby + whole-phrase grouping +
// hover (~280ms) / Alt-click gloss popover.
//
// Invariants:
//   - NEVER mutates underlying document text, Automerge CRDT state, or `@stet/trace` offsets.
//   - Skips active IME composition (`view.composing`) so Chinese typing stays 100% glitch-free.
//   - Normal click places cursor normally (zero editing friction); hover or Option/Alt-click
//     opens the shared floating popover without stealing editor focus.
//   - Viewport-scoped & line-cached via `cjk-client.js` so editing one line never re-fetches
//     unrelated lines.

import { StateEffect } from '@codemirror/state'
import { Decoration, EditorView, ViewPlugin } from '@codemirror/view'

import { getSharedCjkClient, hasCjk, toneOf } from './cjk-client.js'
import { getSharedCjkPopover } from './cjk-popover.js'
import { ensureCjkStyles } from './cjk-styles.js'

const HOVER_INTENT_MS = 280
const cjkRefreshEffect = StateEffect.define()

/**
 * Convert rune indices (`start`/`end` from `Array.from(lineText)`) to UTF-16 code-unit offsets
 * for CodeMirror 6 positions. Crucial for CJK Extension B-F surrogate pairs!
 */
export function buildRuneToUtf16Offsets(text) {
  const offsets = [0]
  let utf16 = 0
  for (const ch of text) {
    utf16 += ch.length
    offsets.push(utf16)
  }
  return offsets
}

export function createCjkCm6Extension({ client = null, popover = null, hoverDelayMs = HOVER_INTENT_MS } = {}) {
  const c = client || getSharedCjkClient()
  const pop = popover || getSharedCjkPopover({ client: c })

  const plugin = ViewPlugin.fromClass(
    class CjkCm6Plugin {
      constructor(view) {
        this.view = view
        this.destroyed = false
        this.pendingLines = new Set()
        this.spanLookup = new Map() // `${from}:${to}` -> { span, context }
        this.hoverTimer = null
        this.decorations = Decoration.none
        ensureCjkStyles(view.dom.ownerDocument)

        this.unsubLexicon = c.subscribeLexicon(() => {
          if (!this.destroyed) {
            this.view.dispatch({ effects: cjkRefreshEffect.of(null) })
          }
        })

        this.decorations = this.buildDecorations(view)
      }

      update(update) {
        const refreshed = update.transactions.some((tr) =>
          tr.effects.some((ef) => ef.is(cjkRefreshEffect)))
        if (update.docChanged || update.viewportChanged || refreshed) {
          if (!update.view.composing) {
            this.decorations = this.buildDecorations(update.view)
          }
        }
      }

      buildDecorations(view) {
        this.spanLookup.clear()
        const ranges = []
        const seenLines = new Set()

        for (const { from, to } of view.visibleRanges) {
          let pos = from
          while (pos <= to) {
            const line = view.state.doc.lineAt(pos)
            if (!seenLines.has(line.number)) {
              seenLines.add(line.number)
              const lineText = line.text
              if (hasCjk(lineText)) {
                ranges.push(Decoration.line({ class: 'stet-cjk-cm-line' }).range(line.from))
                const ann = c.getCached(lineText)
                if (ann && Array.isArray(ann.spans) && ann.spans.length > 0) {
                  const utf16 = buildRuneToUtf16Offsets(lineText)
                  const pyPerChar = Array.isArray(ann.pinyinPerChar) ? ann.pinyinPerChar : []
                  for (const span of ann.spans) {
                    const spanFrom = line.from + (utf16[span.start] ?? 0)
                    const spanTo = line.from + (utf16[span.end] ?? 0)
                    if (spanTo <= spanFrom || spanTo > line.to) continue
                    const spanKey = `${spanFrom}:${spanTo}`
                    this.spanLookup.set(spanKey, { span, context: lineText })

                    ranges.push(
                      Decoration.mark({
                        class: 'stet-cjk-cm-word',
                        attributes: {
                          'data-stet-cjk-cm-key': spanKey,
                          'data-cjk-word': span.word,
                        },
                      }).range(spanFrom, spanTo),
                    )

                    for (let rIdx = span.start; rIdx < span.end; rIdx += 1) {
                      const chFrom = line.from + (utf16[rIdx] ?? 0)
                      const chTo = line.from + (utf16[rIdx + 1] ?? 0)
                      if (chTo <= chFrom || chTo > line.to) continue
                      const py = pyPerChar[rIdx] || span.charPinyin?.[rIdx - span.start] || ''
                      const tone = toneOf(py)
                      const attrs = {}
                      if (py) attrs['data-py'] = py
                      if (tone && tone >= 1 && tone <= 4) attrs['data-tone'] = String(tone)
                      ranges.push(
                        Decoration.mark({
                          class: 'stet-cjk-cm-char',
                          attributes: attrs,
                        }).range(chFrom, chTo),
                      )
                    }
                  }
                } else if (!this.pendingLines.has(lineText)) {
                  this.pendingLines.add(lineText)
                  void c.requestAnnotation(lineText).then((res) => {
                    this.pendingLines.delete(lineText)
                    if (!this.destroyed && res) {
                      try {
                        this.view.dispatch({ effects: cjkRefreshEffect.of(null) })
                      } catch { /* view may have torn down */ }
                    }
                  })
                }
              }
            }
            if (line.to >= to) break
            pos = line.to + 1
          }
        }

        return Decoration.set(ranges, true)
      }

      lookupWordEl(el) {
        if (!el || typeof el.closest !== 'function') return null
        const wordEl = el.closest('[data-stet-cjk-cm-key]')
        if (!wordEl) return null
        const key = wordEl.getAttribute('data-stet-cjk-cm-key')
        const entry = key ? this.spanLookup.get(key) : null
        return entry ? { wordEl, ...entry } : null
      }

      clearHover() {
        if (this.hoverTimer !== null) {
          clearTimeout(this.hoverTimer)
          this.hoverTimer = null
        }
      }

      destroy() {
        this.destroyed = true
        this.clearHover()
        if (typeof this.unsubLexicon === 'function') this.unsubLexicon()
      }
    },
    {
      decorations: (v) => v.decorations,
      eventHandlers: {
        mouseover(ev) {
          if (!c.getPrefs().enabled) return
          const hit = this.lookupWordEl(ev.target)
          if (!hit) return
          this.clearHover()
          pop.cancelHoverClose()
          const { wordEl, span, context } = hit
          this.hoverTimer = setTimeout(() => {
            this.hoverTimer = null
            if (!this.destroyed && wordEl.isConnected) {
              pop.open({
                anchor: wordEl,
                span,
                chars: c.getCharsSnapshot(span.word),
                context,
                mode: 'hover',
              })
            }
          }, hoverDelayMs)
        },
        mouseout(ev) {
          const hit = this.lookupWordEl(ev.target)
          if (!hit) return
          const related = ev.relatedTarget
          if (related && hit.wordEl.contains?.(related)) return
          this.clearHover()
          pop.scheduleHoverClose()
        },
        mousedown(ev) {
          this.clearHover()
          if (!ev.altKey || !c.getPrefs().enabled) return
          const hit = this.lookupWordEl(ev.target)
          if (!hit) return
          ev.preventDefault()
          ev.stopPropagation()
          pop.open({
            anchor: hit.wordEl,
            span: hit.span,
            chars: c.getCharsSnapshot(hit.span.word),
            context: hit.context,
            mode: 'click',
          })
        },
        keydown() {
          this.clearHover()
          if (pop.isOpen() && pop.getState()?.mode === 'hover') {
            pop.close()
          }
        },
        compositionend() {
          if (!this.destroyed) {
            this.view.dispatch({ effects: cjkRefreshEffect.of(null) })
          }
        },
      },
    },
  )

  return [plugin]
}
