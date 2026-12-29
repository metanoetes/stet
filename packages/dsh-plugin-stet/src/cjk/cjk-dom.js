// React-reconciliation-safe & streaming-safe global DOM CJK annotator.
//
// Covers every read-only surface outside Stet's own React components — most notably DSH's stock
// conversation chat pane (assistant markdown replies, user prompts, headers, tooltips) and
// standalone `stet serve` HTML views.
//
// Safety invariants:
//   1. Never touches editable elements (`input`, `textarea`, `[contenteditable]`, `.cm-editor`),
//      code blocks (`code`, `pre`, `kbd`, `samp`), `svg`, `script`, `style`, `[data-cjk-skip]`,
//      `[data-stet-cjk-popover]`, or React-managed `[data-stet-cjk-managed]` subtrees.
//   2. Streaming debounce: waits `settleMs` (default 350ms) of mutation quiet per container before
//      annotating so live streaming LLM tokens never thrash.
//   3. Zero React `NotFoundError`: NEVER detaches React's original `Text` node. Instead clears
//      `textNode.data = ''` in place and inserts a sibling `<span data-stet-cjk-mirror="">` linked
//      via `WeakMap`. If React updates `textNode.data` later, the mirror is cleanly replaced; if
//      React unmounts `textNode`, `removeChild(textNode)` succeeds and the observer removes the
//      orphaned mirror span.

import { getSharedCjkClient, hasCjk, isCjkRune, toneOf } from './cjk-client.js'
import { getSharedCjkPopover } from './cjk-popover.js'
import { ensureCjkStyles } from './cjk-styles.js'

const SKIP_SELECTOR = [
  'input',
  'textarea',
  'select',
  'option',
  'script',
  'style',
  'noscript',
  'code',
  'pre',
  'kbd',
  'samp',
  'svg',
  'math',
  'ruby',
  'rt',
  'rp',
  'title',
  '[contenteditable=""]',
  '[contenteditable="true"]',
  '[contenteditable="plaintext-only"]',
  '.cm-editor',
  '[data-stet-cjk-managed]',
  '[data-stet-cjk-mirror]',
  '[data-stet-cjk-popover]',
  '[data-cjk-skip]',
].join(',')

const DEFAULT_SETTLE_MS = 350

function shouldSkipElement(el) {
  if (!el || el.nodeType !== 1) return true
  if (typeof el.closest === 'function' && el.closest(SKIP_SELECTOR)) return true
  return false
}

export function buildMirrorFragment(doc, rawText, annotation, spanRegistry) {
  const frag = doc.createDocumentFragment()
  const runes = Array.from(rawText)
  const spans = Array.isArray(annotation?.spans) ? annotation.spans : []
  const spanByStart = new Map(spans.map((s) => [s.start, s]))
  const pyPerChar = Array.isArray(annotation?.pinyinPerChar) ? annotation.pinyinPerChar : []

  let plainBuf = ''
  let i = 0
  const flushPlain = () => {
    if (!plainBuf) return
    frag.appendChild(doc.createTextNode(plainBuf))
    plainBuf = ''
  }

  while (i < runes.length) {
    const r = runes[i]
    if (!isCjkRune(r)) {
      plainBuf += r
      i += 1
      continue
    }
    flushPlain()

    const span = spanByStart.get(i)
    if (span && span.end > span.start && span.end <= runes.length) {
      const wordEl = doc.createElement('span')
      wordEl.className = 'stet-cjk-word'
      wordEl.setAttribute('role', 'button')
      wordEl.setAttribute('tabindex', '0')
      wordEl.dataset.stetCjkDom = '1'
      wordEl.dataset.cjkWord = span.word
      if (span.pinyin) {
        wordEl.setAttribute('aria-label', `${span.word} (${span.pinyin})`)
      }
      spanRegistry.set(wordEl, {
        span,
        context: rawText.slice(Math.max(0, span.start - 20), Math.min(rawText.length, span.end + 20)),
      })

      for (let k = span.start; k < span.end; k += 1) {
        const ruby = doc.createElement('ruby')
        ruby.className = 'stet-cjk-ruby'
        ruby.appendChild(doc.createTextNode(runes[k]))
        const py = pyPerChar[k] || span.charPinyin?.[k - span.start] || ''
        if (py) {
          const rt = doc.createElement('rt')
          const tone = toneOf(py)
          if (tone && tone >= 1 && tone <= 4) {
            rt.className = `stet-cjk-tone-${tone}`
          }
          rt.textContent = py
          ruby.appendChild(rt)
        }
        wordEl.appendChild(ruby)
      }
      frag.appendChild(wordEl)
      i = span.end
    } else {
      plainBuf += r
      i += 1
    }
  }
  flushPlain()
  return frag
}

export function installCjkDomObserver({
  root = null,
  doc = null,
  client = null,
  popover = null,
  settleMs = DEFAULT_SETTLE_MS,
} = {}) {
  const d = doc || root?.ownerDocument || (typeof document !== 'undefined' ? document : null)
  const targetRoot = root || d?.body || null
  if (!d || !targetRoot) {
    return { dispose() {}, scanNow() {} }
  }

  ensureCjkStyles(d)
  const c = client || getSharedCjkClient({ doc: d })
  const pop = popover || getSharedCjkPopover({ doc: d, client: c })

  const mirrorByTextNode = new WeakMap()
  const originalTextByNode = new WeakMap()
  const mirrorOwnerSet = new Set() // active { textNode, mirror } pairs for cleanup on lexicon refresh
  const spanRegistry = new WeakMap() // HTMLElement -> { span, context }
  const scheduledParents = new Map() // Element -> timeoutId
  let disposed = false
  let mutatingSelf = false

  function removeMirrorFor(textNode, restoreOriginal = false) {
    const mirror = mirrorByTextNode.get(textNode)
    if (mirror) {
      mirrorByTextNode.delete(textNode)
      if (mirror.parentNode) {
        mutatingSelf = true
        try { mirror.parentNode.removeChild(mirror) } finally { mutatingSelf = false }
      }
    }
    if (restoreOriginal) {
      const orig = originalTextByNode.get(textNode)
      if (typeof orig === 'string' && textNode.data === '') {
        mutatingSelf = true
        try { textNode.data = orig } finally { mutatingSelf = false }
      }
    }
    for (const pair of mirrorOwnerSet) {
      if (pair.textNode === textNode) {
        mirrorOwnerSet.delete(pair)
        break
      }
    }
  }

  async function annotateTextNode(textNode) {
    if (disposed || !textNode || !textNode.isConnected) return
    const parent = textNode.parentElement
    if (!parent || shouldSkipElement(parent)) return

    const raw = textNode.data
    if (!hasCjk(raw)) return

    const ann = await c.requestAnnotation(raw)
    if (disposed || !ann || !Array.isArray(ann.spans) || ann.spans.length === 0) return
    // Ensure node was not modified or detached while awaiting annotation
    if (!textNode.isConnected || textNode.parentElement !== parent || textNode.data !== raw) return

    removeMirrorFor(textNode, false)

    const mirror = d.createElement('span')
    mirror.dataset.stetCjkMirror = '1'
    mirror.appendChild(buildMirrorFragment(d, raw, ann, spanRegistry))

    mutatingSelf = true
    try {
      originalTextByNode.set(textNode, raw)
      textNode.data = ''
      parent.insertBefore(mirror, textNode.nextSibling)
      mirrorByTextNode.set(textNode, mirror)
      mirrorOwnerSet.add({ textNode, mirror })
    } finally {
      mutatingSelf = false
    }
  }

  function scanSubtree(container) {
    if (disposed || !container || !container.isConnected) return
    if (container.nodeType === 1 && shouldSkipElement(container)) return
    if (typeof d.createTreeWalker !== 'function') return

    const walker = d.createTreeWalker(
      container,
      4, // NodeFilter.SHOW_TEXT
      {
        acceptNode(node) {
          if (!node.data || !hasCjk(node.data)) return 2 // FILTER_REJECT
          if (shouldSkipElement(node.parentElement)) return 2
          return 1 // FILTER_ACCEPT
        },
      },
    )
    const nodes = []
    let cur = walker.nextNode()
    while (cur) {
      nodes.push(cur)
      cur = walker.nextNode()
    }
    for (const textNode of nodes) {
      void annotateTextNode(textNode)
    }
  }

  function scheduleScan(el) {
    if (disposed || !el || el.nodeType !== 1 || shouldSkipElement(el)) return
    const prev = scheduledParents.get(el)
    if (prev !== undefined) clearTimeout(prev)
    const id = setTimeout(() => {
      scheduledParents.delete(el)
      scanSubtree(el)
    }, settleMs)
    scheduledParents.set(el, id)
  }

  function cleanupRemovedTree(node) {
    if (!node) return
    if (node.nodeType === 3) {
      removeMirrorFor(node, false)
      return
    }
    if (node.nodeType === 1 && node.childNodes?.length) {
      for (const child of node.childNodes) {
        cleanupRemovedTree(child)
      }
    }
  }

  let observer = null
  if (typeof MutationObserver === 'function') {
    observer = new MutationObserver((records) => {
      if (disposed || mutatingSelf) return
      for (const rec of records) {
        if (rec.type === 'characterData') {
          const tNode = rec.target
          if (tNode && tNode.nodeType === 3) {
            // React updated this text node (e.g. streaming chunk or re-render): drop stale mirror
            if (mirrorByTextNode.has(tNode) && tNode.data !== '') {
              removeMirrorFor(tNode, false)
            }
            if (hasCjk(tNode.data) && tNode.parentElement) {
              scheduleScan(tNode.parentElement)
            }
          }
        } else if (rec.type === 'childList') {
          for (const removed of rec.removedNodes || []) {
            cleanupRemovedTree(removed)
          }
          for (const added of rec.addedNodes || []) {
            if (added.nodeType === 3 && hasCjk(added.data) && added.parentElement) {
              scheduleScan(added.parentElement)
            } else if (added.nodeType === 1 && !shouldSkipElement(added)) {
              scheduleScan(added)
            }
          }
        }
      }
    })
    observer.observe(targetRoot, {
      childList: true,
      characterData: true,
      subtree: true,
    })
  }

  // Delegated click & keyboard handler for all DOM-annotated CJK phrases
  const activateWord = (wordEl, ev) => {
    const entry = spanRegistry.get(wordEl)
    if (!entry || !c.getPrefs().enabled) return
    ev.stopPropagation()
    pop.open({
      anchor: wordEl,
      span: entry.span,
      chars: c.getCharsSnapshot(entry.span.word),
      context: entry.context,
      mode: 'click',
    })
  }

  const onClick = (ev) => {
    const target = ev.target
    if (!target || typeof target.closest !== 'function') return
    const wordEl = target.closest('.stet-cjk-word[data-stet-cjk-dom="1"]')
    if (wordEl) activateWord(wordEl, ev)
  }

  const onKeyDown = (ev) => {
    if (ev.key !== 'Enter' && ev.key !== ' ') return
    const target = ev.target
    if (!target || typeof target.closest !== 'function') return
    const wordEl = target.closest('.stet-cjk-word[data-stet-cjk-dom="1"]')
    if (wordEl) {
      ev.preventDefault()
      activateWord(wordEl, ev)
    }
  }

  targetRoot.addEventListener('click', onClick)
  targetRoot.addEventListener('keydown', onKeyDown)

  // Re-annotate mirrored nodes when personal override or AI gloss updates
  const unsubLexicon = c.subscribeLexicon((word) => {
    if (disposed || !word) return
    for (const pair of Array.from(mirrorOwnerSet)) {
      const orig = originalTextByNode.get(pair.textNode)
      if (!pair.textNode.isConnected) {
        removeMirrorFor(pair.textNode, false)
      } else if (typeof orig === 'string' && orig.includes(word)) {
        removeMirrorFor(pair.textNode, true)
        void annotateTextNode(pair.textNode)
      }
    }
  })

  // Initial scan of existing DOM content
  scanSubtree(targetRoot)

  return {
    scanNow: () => scanSubtree(targetRoot),
    dispose() {
      disposed = true
      if (observer) {
        observer.disconnect()
        observer = null
      }
      for (const timerId of scheduledParents.values()) clearTimeout(timerId)
      scheduledParents.clear()
      targetRoot.removeEventListener('click', onClick)
      targetRoot.removeEventListener('keydown', onKeyDown)
      unsubLexicon()
      for (const pair of Array.from(mirrorOwnerSet)) {
        removeMirrorFor(pair.textNode, true)
      }
    },
  }
}
