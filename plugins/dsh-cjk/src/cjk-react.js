// React `<CjkText />` component & zero-overhead `renderCjk(React, text)` helper for
// Stet's own React surfaces (Memome Hasse Inspector, Subconscious `wen` Inbox, Field & Arrows,
// Margin Cards, Ghost Scrubber, Burst Map, Genesis Census, and Living Credo).

import { getSharedCjkClient, hasCjk, isCjkRune, toneOf } from './cjk-client.js'
import { getSharedCjkPopover } from './cjk-popover.js'
import { ensureCjkStyles } from './cjk-styles.js'

const componentCache = new WeakMap()

export function createCjkTextComponent(React, { client = null, popover = null } = {}) {
  const h = React.createElement
  const { useEffect, useState } = React

  return function CjkText({ text, context = '', className = '' }) {
    const str = typeof text === 'string' ? text : String(text ?? '')
    const c = client || getSharedCjkClient()
    const pop = popover || getSharedCjkPopover({ client: c })

    const [annotation, setAnnotation] = useState(() => (hasCjk(str) ? c.getCached(str) : null))
    const [revision, setRevision] = useState(0)

    useEffect(() => {
      ensureCjkStyles()
    }, [])

    useEffect(() => {
      if (!hasCjk(str)) {
        setAnnotation(null)
        return undefined
      }
      let cancelled = false
      const syncHit = c.getCached(str)
      if (syncHit) {
        setAnnotation(syncHit)
        return undefined
      }
      void c.requestAnnotation(str).then((res) => {
        if (!cancelled && res) setAnnotation(res)
      })
      return () => { cancelled = true }
    }, [str, revision, c])

    useEffect(() => {
      if (!hasCjk(str)) return undefined
      return c.subscribeLexicon((word) => {
        if (word && str.includes(word)) {
          setRevision((r) => r + 1)
        }
      })
    }, [str, c])

    if (!hasCjk(str)) {
      return className ? h('span', { className }, str) : str
    }

    if (!annotation || !Array.isArray(annotation.spans) || annotation.spans.length === 0) {
      return h('span', { className: className || undefined, 'data-stet-cjk-managed': '' }, str)
    }

    const runes = Array.from(str)
    const spanByStart = new Map(annotation.spans.map((s) => [s.start, s]))
    const pyPerChar = Array.isArray(annotation.pinyinPerChar) ? annotation.pinyinPerChar : []
    const children = []
    let plainBuf = ''
    let i = 0

    const flushPlain = (keyIdx) => {
      if (!plainBuf) return
      children.push(h('span', { key: `t-${keyIdx}` }, plainBuf))
      plainBuf = ''
    }

    while (i < runes.length) {
      const r = runes[i]
      if (!isCjkRune(r)) {
        plainBuf += r
        i += 1
        continue
      }
      flushPlain(i)

      const span = spanByStart.get(i)
      if (span && span.end > span.start && span.end <= runes.length) {
        const wordRunes = runes.slice(span.start, span.end)
        const spanCtx = context || str.slice(Math.max(0, span.start - 20), Math.min(str.length, span.end + 20))
        children.push(
          h('span', {
            key: `w-${span.start}`,
            className: 'stet-cjk-word',
            role: 'button',
            tabIndex: 0,
            'data-cjk-word': span.word,
            'aria-label': span.pinyin ? `${span.word} (${span.pinyin})` : span.word,
            onClick: (ev) => {
              ev.stopPropagation()
              pop.open({
                anchor: ev.currentTarget,
                span,
                chars: c.getCharsSnapshot(span.word),
                context: spanCtx,
                mode: 'click',
              })
            },
            onKeyDown: (ev) => {
              if (ev.key === 'Enter' || ev.key === ' ') {
                ev.preventDefault()
                ev.stopPropagation()
                pop.open({
                  anchor: ev.currentTarget,
                  span,
                  chars: c.getCharsSnapshot(span.word),
                  context: spanCtx,
                  mode: 'click',
                })
              }
            },
          }, wordRunes.map((ch, k) => {
            const py = pyPerChar[span.start + k] || span.charPinyin?.[k] || ''
            const tone = toneOf(py)
            const rtClass = tone && tone >= 1 && tone <= 4 ? `stet-cjk-tone-${tone}` : undefined
            return h('ruby', { key: `c-${span.start + k}`, className: 'stet-cjk-ruby' },
              ch,
              py ? h('rt', { className: rtClass }, py) : null)
          })),
        )
        i = span.end
      } else {
        plainBuf += r
        i += 1
      }
    }
    flushPlain(i)

    return h('span', {
      className: className || undefined,
      'data-stet-cjk-managed': '',
    }, children)
  }
}

/**
 * Convenience helper for Stet's `h(...)` components: returns plain `text` untouched when there
 * are zero CJK characters (zero extra React fibers on English-only prose!), and wraps CJK-bearing
 * strings in `<CjkText />`.
 */
export function renderCjk(React, text, options = null) {
  if (typeof text !== 'string' || !hasCjk(text)) return text
  let Comp = componentCache.get(React)
  if (!Comp) {
    Comp = createCjkTextComponent(React)
    componentCache.set(React, Comp)
  }
  return React.createElement(Comp, {
    text,
    context: options?.context || '',
    className: options?.className || '',
  })
}
