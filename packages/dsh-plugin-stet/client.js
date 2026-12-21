window.__ModuleLoader__.load({
  id: '@stet/dsh-plugin-stet',
  factory(require) {
    const React = require('react')
    const h = React.createElement
    const { useState, useEffect, useCallback, useMemo, useRef, useContext } = React

    const PANEL_ID = 'stet'
    const API_URL = '/api/stet'
    const PULSE_SCHEMA = 'stet.pulse.batch.v1'
    const PULSE_INTERVAL_MS = 1000
    const ROOT_KEY = '\u0000new-thread'
    const EMPTY = []
    const EMPTY_SET = new Set()

    const StetContext = React.createContext(null)

    /* ------------------------------------------------------------------ host */

    async function callHost(method, params) {
      if (typeof fetch !== 'function') {
        throw new Error('This browser does not support fetch.')
      }
      let response
      try {
        response = await fetch(API_URL, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
          credentials: 'same-origin',
          body: JSON.stringify({ method: method, params: params || {} }),
        })
      } catch (err) {
        throw new Error('The Stet host route is unavailable. ' + (err && err.message ? err.message : ''))
      }
      let text = ''
      try {
        text = await response.text()
      } catch (err) {
        text = ''
      }
      let payload = null
      try {
        payload = text ? JSON.parse(text) : null
      } catch (err) {
        payload = null
      }
      if (!response.ok) {
        const hostMessage = payload && payload.error && payload.error.message ? payload.error.message : ''
        throw new Error(
          'The Stet host answered HTTP ' + response.status +
          (hostMessage ? ': ' + hostMessage : '. The route may not be installed yet.'),
        )
      }
      if (payload === null || typeof payload !== 'object') {
        throw new Error('The Stet host route returned an unexpected response.')
      }
      if (payload.ok !== true) {
        const error = payload.error && typeof payload.error === 'object' ? payload.error : {}
        const failure = new Error(
          error.message || 'The Stet host refused the request' + (error.code ? ' (' + error.code + ')' : '') + '.',
        )
        failure.code = error.code
        throw failure
      }
      return payload.value
    }

    function errorMessage(error) {
      if (error && typeof error.message === 'string' && error.message) return error.message
      return String(error || 'Unknown error')
    }

    function asArray(value) {
      return Array.isArray(value) ? value : EMPTY
    }

    function normalizeState(value) {
      if (!value || typeof value !== 'object' || Array.isArray(value)) {
        throw new Error('The Stet host returned an unexpected state.')
      }
      return {
        author_pubkey: typeof value.author_pubkey === 'string' ? value.author_pubkey : null,
        posts: asArray(value.posts).filter((post) => post && typeof post === 'object' && typeof post.post_id === 'string'),
        edges: asArray(value.edges).filter((edge) => edge && typeof edge === 'object'),
        bursts: asArray(value.bursts).filter((burst) => burst && typeof burst === 'object'),
      }
    }

    /* ----------------------------------------------------------- post helpers */

    function postNodes(post) {
      const nodes = asArray(post && post.nodes).filter((node) => node && typeof node === 'object')
      return nodes.slice().sort((left, right) => {
        const lo = Number(left.ordinal)
        const ro = Number(right.ordinal)
        if (Number.isFinite(lo) && Number.isFinite(ro) && lo !== ro) return lo - ro
        return String(left.node_id || '').localeCompare(String(right.node_id || ''))
      })
    }

    function firstNodeId(post) {
      const nodes = postNodes(post)
      return nodes.length > 0 && typeof nodes[0].node_id === 'string' ? nodes[0].node_id : null
    }

    function postMarkdown(post) {
      return postNodes(post).map((node) => {
        const raw = typeof node.text === 'string' ? node.text : ''
        if (node.kind === 'heading' && raw.trim() !== '' && !/^\s{0,3}#{1,6}\s/.test(raw)) {
          return '### ' + raw.trim()
        }
        return raw
      }).filter((part) => part.trim() !== '').join('\n\n')
    }

    function shortKey(value) {
      const text = String(value || '')
      if (!text) return 'unknown'
      return text.length > 10 ? text.slice(0, 8) + '\u2026' : text
    }

    function formatCreatedAt(value) {
      const ms = Number(value)
      if (!Number.isFinite(ms) || ms <= 0) return null
      const date = new Date(ms)
      if (Number.isNaN(date.getTime())) return null
      try {
        return {
          dateTime: date.toISOString(),
          label: date.toLocaleString(undefined, {
            year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit',
          }),
        }
      } catch (err) {
        return null
      }
    }

    function compareByCreation(left, right) {
      const lt = Number(left.created_at)
      const rt = Number(right.created_at)
      const lv = Number.isFinite(lt) ? lt : 0
      const rv = Number.isFinite(rt) ? rt : 0
      if (lv !== rv) return lv - rv
      return String(left.post_id).localeCompare(String(right.post_id))
    }

    /** Strict causal forest from parent_post_id. Edges never affect nesting. */
    function buildForest(posts) {
      const byId = new Map()
      const list = asArray(posts)
      for (const post of list) {
        if (!post || typeof post.post_id !== 'string') continue
        if (!byId.has(post.post_id)) byId.set(post.post_id, post)
      }
      const childrenById = new Map()
      const roots = []
      for (const post of byId.values()) {
        const parentId = post.parent_post_id
        if (typeof parentId === 'string' && parentId !== post.post_id && byId.has(parentId)) {
          const bucket = childrenById.get(parentId)
          if (bucket) bucket.push(post)
          else childrenById.set(parentId, [post])
        } else {
          roots.push(post)
        }
      }
      roots.sort(compareByCreation)
      for (const bucket of childrenById.values()) bucket.sort(compareByCreation)

      // Tolerate malformed state: a cycle (or an orphan chain) must still be visible and
      // must never recurse forever. Promote unreachable posts to roots; rendering guards
      // against a repeated ancestor.
      const reachable = new Set()
      const visit = (post, stack) => {
        if (reachable.has(post.post_id) || stack.has(post.post_id)) return
        stack.add(post.post_id)
        reachable.add(post.post_id)
        for (const child of childrenById.get(post.post_id) || EMPTY) visit(child, stack)
        stack.delete(post.post_id)
      }
      for (const root of roots.slice()) visit(root, new Set())
      for (const post of byId.values()) if (!reachable.has(post.post_id)) roots.push(post)
      roots.sort(compareByCreation)
      return { roots, childrenById }
    }

    function groupEdges(edges) {
      const map = new Map()
      for (const edge of asArray(edges)) {
        if (!edge || typeof edge !== 'object') continue
        const source = typeof edge.source_post_id === 'string' ? edge.source_post_id : null
        const target = typeof edge.target_post_id === 'string' ? edge.target_post_id : null
        const ids = new Set([source, target].filter(Boolean))
        for (const id of ids) {
          const bucket = map.get(id)
          if (bucket) bucket.push(edge)
          else map.set(id, [edge])
        }
      }
      return map
    }

    function collectFlairs(edges, postId) {
      const seen = new Set()
      const result = []
      for (const edge of asArray(edges)) {
        if (!edge || typeof edge !== 'object') continue
        const type = typeof edge.edge_type === 'string' && edge.edge_type.trim() ? edge.edge_type.trim() : 'edge'
        const status = typeof edge.status === 'string' && edge.status ? edge.status : 'canon'
        const key = type + '\u0000' + status
        if (seen.has(key)) continue
        seen.add(key)
        const source = edge.source_post_id === postId
        const target = edge.target_post_id === postId
        const glyph = source && target ? '\u2194' : source ? '\u2192' : '\u2190'
        result.push({
          key: key,
          type: type,
          status: status,
          glyph: glyph,
          rationale: typeof edge.rationale === 'string' ? edge.rationale : '',
        })
      }
      return result
    }

    function lastBurst(bursts) {
      let best = null
      for (const burst of asArray(bursts)) {
        if (!burst || typeof burst !== 'object') continue
        if (best === null) { best = burst; continue }
        const bi = Number(burst.burst_id)
        const pi = Number(best.burst_id)
        if (Number.isFinite(bi) && Number.isFinite(pi)) {
          if (bi > pi) best = burst
        } else if (Number(burst.t_end_hw_us) >= Number(best.t_end_hw_us)) {
          best = burst
        }
      }
      return best
    }

    /* --------------------------------------------------------------- markdown */

    function safeHref(raw) {
      const value = String(raw == null ? '' : raw).trim()
      if (!value) return null
      if (/^(https?:|mailto:)/i.test(value)) return value
      if (value.startsWith('/') && !value.startsWith('//')) return value
      if (value.startsWith('#')) return value
      return null
    }

    function startsMarkdownBlock(line) {
      return /^\s{0,3}(`{3,}|~{3,})/.test(line) ||
        /^\s{0,3}#{1,6}(?:\s+|$)/.test(line) ||
        /^\s{0,3}>\s?/.test(line) ||
        /^\s{0,3}(?:[-*+]|\d{1,9}[.)])\s+/.test(line) ||
        /^\s{0,3}([-*_])(?:\s*\1){2,}\s*$/.test(line)
    }

    function parseMarkdown(source) {
      const text = String(source == null ? '' : source).replace(/\r\n?/g, '\n')
      const lines = text.split('\n')
      const blocks = []
      let i = 0
      while (i < lines.length) {
        const line = lines[i]
        if (/^\s*$/.test(line)) { i += 1; continue }

        const fence = /^\s{0,3}(`{3,}|~{3,})(.*)$/.exec(line)
        if (fence) {
          const marks = fence[1]
          const marker = marks.charAt(0)
          const info = String(fence[2] || '').trim().split(/\s+/)[0] || ''
          const indent = (line.match(/^\s*/) || [''])[0].length
          i += 1
          const code = []
          while (i < lines.length) {
            const candidate = lines[i].trim()
            let onlyMarker = candidate.length >= marks.length
            for (let n = 0; onlyMarker && n < candidate.length; n += 1) {
              if (candidate.charAt(n) !== marker) onlyMarker = false
            }
            if (onlyMarker) { i += 1; break }
            code.push(indent > 0 ? lines[i].slice(Math.min(indent, lines[i].length)) : lines[i])
            i += 1
          }
          blocks.push({ type: 'code', lang: info, text: code.join('\n') })
          continue
        }

        const heading = /^\s{0,3}(#{1,6})(?:\s+|$)(.*)$/.exec(line)
        if (heading) {
          blocks.push({
            type: 'heading',
            level: heading[1].length,
            text: heading[2].replace(/\s+#+\s*$/, '').trim(),
          })
          i += 1
          continue
        }

        if (/^\s{0,3}([-*_])(?:\s*\1){2,}\s*$/.test(line)) {
          blocks.push({ type: 'hr' })
          i += 1
          continue
        }

        if (/^\s{0,3}>\s?/.test(line)) {
          const quote = []
          while (i < lines.length && /^\s{0,3}>\s?/.test(lines[i])) {
            quote.push(lines[i].replace(/^\s{0,3}>\s?/, ''))
            i += 1
          }
          blocks.push({ type: 'quote', text: quote.join('\n') })
          continue
        }

        const unordered = /^\s{0,3}[-*+]\s+(.*)$/.exec(line)
        const ordered = unordered ? null : /^\s{0,3}(\d{1,9})[.)]\s+(.*)$/.exec(line)
        if (unordered || ordered) {
          const isOrdered = !unordered
          const start = ordered ? Number(ordered[1]) : 1
          const items = []
          let current = null
          while (i < lines.length) {
            const candidate = lines[i]
            const next = isOrdered
              ? /^\s{0,3}\d{1,9}[.)]\s+(.*)$/.exec(candidate)
              : /^\s{0,3}[-*+]\s+(.*)$/.exec(candidate)
            if (next) {
              current = [next[1]]
              items.push(current)
              i += 1
              continue
            }
            if (/^\s*$/.test(candidate)) break
            if (/^\s+/.test(candidate) && current) {
              current.push(candidate.trim())
              i += 1
              continue
            }
            break
          }
          blocks.push({
            type: 'list',
            ordered: isOrdered,
            start: start,
            items: items.map((parts) => parts.join(' ')),
          })
          continue
        }

        const paragraph = []
        while (i < lines.length) {
          const candidate = lines[i]
          if (/^\s*$/.test(candidate)) break
          if (paragraph.length > 0 && startsMarkdownBlock(candidate)) break
          paragraph.push(candidate.trim())
          i += 1
        }
        if (paragraph.length > 0) {
          blocks.push({ type: 'paragraph', text: paragraph.join('\n') })
        } else {
          i += 1
        }
      }
      return blocks
    }

    const INLINE_PATTERN = '(`+)([\\s\\S]*?)\\1|\\*\\*([\\s\\S]+?)\\*\\*|~~([\\s\\S]+?)~~|\\*([^*\\n]+?)\\*|\\[([^\\]\\n]+)\\]\\(([^)\\s]+)\\)|\\\\([\\\\`*_{}\\[\\]()#+\\-.!>~|])'

    function pushPlainText(out, value, keyPrefix) {
      const pieces = String(value).split('\n')
      for (let index = 0; index < pieces.length; index += 1) {
        if (index > 0) out.push(h('br', { key: keyPrefix + '-br' + out.length }))
        if (pieces[index]) out.push(pieces[index])
      }
    }

    function renderInline(text, keyPrefix) {
      const source = String(text == null ? '' : text)
      const out = []
      const pattern = new RegExp(INLINE_PATTERN, 'g')
      let last = 0
      let match
      while ((match = pattern.exec(source)) !== null) {
        if (match.index > last) pushPlainText(out, source.slice(last, match.index), keyPrefix)
        const key = keyPrefix + '-i' + out.length
        if (match[2] !== undefined) {
          out.push(h('code', { key: key, className: 'stet-mdCode' }, match[2]))
        } else if (match[3] !== undefined) {
          out.push(h('strong', { key: key }, renderInline(match[3], key)))
        } else if (match[4] !== undefined) {
          out.push(h('del', { key: key }, renderInline(match[4], key)))
        } else if (match[5] !== undefined) {
          out.push(h('em', { key: key }, renderInline(match[5], key)))
        } else if (match[6] !== undefined) {
          const href = safeHref(match[7])
          if (href) {
            out.push(h('a', { key: key, href: href, target: '_blank', rel: 'noopener noreferrer' }, renderInline(match[6], key)))
          } else {
            pushPlainText(out, match[0], keyPrefix)
          }
        } else if (match[8] !== undefined) {
          pushPlainText(out, match[8], keyPrefix)
        }
        if (match[0].length === 0) pattern.lastIndex += 1
        last = pattern.lastIndex
      }
      if (last < source.length) pushPlainText(out, source.slice(last), keyPrefix)
      return out
    }

    function renderMarkdownBlocks(blocks, keyPrefix) {
      return blocks.map((block, index) => {
        const key = keyPrefix + '-' + index
        if (block.type === 'heading') {
          const level = Math.max(1, Math.min(6, Number(block.level) || 1))
          return h('h' + level, { key: key, className: 'stet-mdHeading' }, renderInline(block.text, key))
        }
        if (block.type === 'code') {
          return h('pre', { key: key, className: 'stet-mdPre' },
            h('code', block.lang ? { className: 'language-' + block.lang } : null, block.text))
        }
        if (block.type === 'quote') {
          return h('blockquote', { key: key, className: 'stet-mdQuote' },
            renderMarkdownBlocks(parseMarkdown(block.text), key))
        }
        if (block.type === 'list') {
          return h(block.ordered ? 'ol' : 'ul', {
            key: key,
            className: 'stet-mdList',
            start: block.ordered && block.start !== 1 ? block.start : undefined,
          }, block.items.map((item, itemIndex) => h('li', { key: key + '-li' + itemIndex },
            renderInline(item, key + '-li' + itemIndex))))
        }
        if (block.type === 'hr') return h('hr', { key: key, className: 'stet-mdHr' })
        return h('p', { key: key, className: 'stet-mdP' }, renderInline(block.text, key))
      })
    }

    /** Minimal Markdown as React elements. No raw HTML path exists. */
    function Markdown({ text }) {
      const blocks = useMemo(() => parseMarkdown(text), [text])
      return h('div', { className: 'stet-md' }, renderMarkdownBlocks(blocks, 'md'))
    }

    /* ------------------------------------------------------------------ pulse */

    function randomHex(bytes) {
      const out = []
      try {
        if (typeof crypto !== 'undefined' && crypto && typeof crypto.getRandomValues === 'function') {
          const buffer = new Uint8Array(bytes)
          crypto.getRandomValues(buffer)
          for (let i = 0; i < bytes; i += 1) out.push(buffer[i].toString(16).padStart(2, '0'))
          return out.join('')
        }
      } catch (err) {
        // fall through to Math.random
      }
      for (let i = 0; i < bytes; i += 1) {
        out.push(Math.floor(Math.random() * 256).toString(16).padStart(2, '0'))
      }
      return out.join('')
    }

    function nowUs() {
      if (typeof performance !== 'undefined' && performance && typeof performance.now === 'function') {
        return Math.max(0, Math.round(performance.now() * 1000))
      }
      return Math.max(0, Math.round(Date.now() * 1000))
    }

    function readEventStamp(native) {
      const raw = native ? Number(native.timeStamp) : NaN
      if (Number.isFinite(raw) && raw >= 0) {
        return { us: Math.max(0, Math.round(raw * 1000)), source: 'event_timeStamp' }
      }
      return { us: nowUs(), source: 'performance_fallback' }
    }

    function readModifiers(native) {
      return {
        alt: !!(native && native.altKey),
        ctrl: !!(native && native.ctrlKey),
        meta: !!(native && native.metaKey),
        shift: !!(native && native.shiftKey),
      }
    }

    function isTypingKey(native, modifiers, isComposing) {
      if (isComposing) return false
      if (modifiers.ctrl || modifiers.meta || modifiers.alt) return false
      const key = native && typeof native.key === 'string' ? native.key : ''
      return key.length === 1
    }

    /* --------------------------------------------------------------- composer */

    let composerIdSeed = 0

    function Composer(props) {
      const composerKey = props.composerKey
      const parentId = props.parentId
      const draft = props.draft
      const focusNonce = props.focusNonce
      const onDraftChange = props.onDraftChange
      const onCancel = props.onCancel
      const onPosted = props.onPosted
      const onPulseIngested = props.onPulseIngested

      const textareaRef = useRef(null)
      const idRef = useRef(null)
      if (idRef.current === null) {
        composerIdSeed += 1
        idRef.current = 'stet-composer-' + composerIdSeed
      }
      const inputId = idRef.current
      const [busy, setBusy] = useState(false)
      const [error, setError] = useState(null)
      const [pulseInfo, setPulseInfo] = useState({ captured: 0, batches: 0, pending: 0 })
      const [pulseError, setPulseError] = useState(null)
      const sessionRef = useRef(null)
      const timingRef = useRef({ held: {}, last: null })
      const composingRef = useRef(false)
      const mountedRef = useRef(true)
      const flushRef = useRef(null)

      if (sessionRef.current === null) {
        // The doc being written to is the post this composer was opened for. A new root has no
        // post yet; its buffered events are rebound to the created post right after createPost.
        sessionRef.current = {
          docId: typeof props.docId === 'string' && props.docId ? props.docId : null,
          nodeId: typeof props.nodeId === 'string' && props.nodeId ? props.nodeId : null,
          sessionId: randomHex(16),
          nextSeq: 1,
          nextBatchSeq: 1,
          events: [],
          chain: Promise.resolve(true),
          batches: 0,
          captured: 0,
          lastError: null,
        }
      }

      const publishPulse = () => {
        if (!mountedRef.current) return
        const session = sessionRef.current
        setPulseInfo({ captured: session.captured, batches: session.batches, pending: session.events.length })
        setPulseError(session.lastError || null)
      }

      const flushPulse = (reason, options) => {
        const session = sessionRef.current
        if (!session) return Promise.resolve(true)
        const force = !!(options && options.force)
        const run = async () => {
          if (!session.docId) return !force
          const count = session.events.length
          if (count === 0 && !force) return true
          const batch = {
            schema: PULSE_SCHEMA,
            session_id: session.sessionId,
            doc_id: session.docId,
            batch_seq: session.nextBatchSeq,
            adapter: 'dsh-slot',
            flushed_at_hw_us: nowUs(),
            close_reason: reason,
            events: session.events.slice(0, count),
            dropped: [],
          }
          try {
            await callHost('ingestPulse', { post_id: session.docId, batch: batch })
            session.events.splice(0, count)
            session.nextBatchSeq += 1
            session.batches += 1
            session.lastError = null
            publishPulse()
            if (options && options.refresh && mountedRef.current) onPulseIngested()
            return true
          } catch (err) {
            session.lastError = errorMessage(err)
            publishPulse()
            return false
          }
        }
        const task = session.chain.then(run, run)
        session.chain = task.then(() => undefined, () => undefined)
        return task
      }
      flushRef.current = flushPulse

      const pushPulse = (event) => {
        const session = sessionRef.current
        session.events.push(event)
        session.captured += 1
        publishPulse()
      }

      const handleKeyDown = (reactEvent) => {
        const native = reactEvent && reactEvent.nativeEvent ? reactEvent.nativeEvent : reactEvent
        if (!native) return
        const session = sessionRef.current
        const stamp = readEventStamp(native)
        const modifiers = readModifiers(native)
        const key = typeof native.key === 'string' ? native.key : ''
        const code = typeof native.code === 'string' ? native.code : ''
        const isComposing = composingRef.current || native.isComposing === true || native.keyCode === 229 || key === 'Process'
        const typing = isTypingKey(native, modifiers, isComposing)
        const timing = timingRef.current
        let flight = null
        let rollover = false
        if (typing && native.repeat !== true) {
          if (timing.last) {
            if (timing.last.upTs === null) {
              rollover = true
            } else {
              flight = stamp.us - timing.last.upTs
              rollover = flight < 0
            }
          }
          timing.last = { code: code, downTs: stamp.us, upTs: null }
          timing.held[code] = stamp.us
        }
        pushPulse({
          session_id: session.sessionId,
          doc_id: session.docId || '',
          node_id: session.nodeId || null,
          seq: session.nextSeq,
          hw_ts_us: stamp.us,
          kind: 'keydown',
          payload: {
            clock_source: stamp.source,
            key: key,
            code: code,
            repeat: native.repeat === true,
            is_composing: isComposing,
            modifiers: modifiers,
            typing_key: typing,
            flight_us: flight,
            rollover: rollover,
          },
        })
        session.nextSeq += 1
      }

      const handleKeyUp = (reactEvent) => {
        const native = reactEvent && reactEvent.nativeEvent ? reactEvent.nativeEvent : reactEvent
        if (!native) return
        const session = sessionRef.current
        const stamp = readEventStamp(native)
        const modifiers = readModifiers(native)
        const key = typeof native.key === 'string' ? native.key : ''
        const code = typeof native.code === 'string' ? native.code : ''
        const isComposing = composingRef.current || native.isComposing === true || native.keyCode === 229 || key === 'Process'
        const typing = isTypingKey(native, modifiers, isComposing)
        let dwell = null
        if (typing) {
          const timing = timingRef.current
          const downTs = timing.held[code]
          if (typeof downTs === 'number') {
            dwell = stamp.us - downTs
            if (dwell < 0) dwell = null
            delete timing.held[code]
          }
          if (timing.last && timing.last.code === code && timing.last.upTs === null) {
            timing.last.upTs = stamp.us
          }
        }
        pushPulse({
          session_id: session.sessionId,
          doc_id: session.docId || '',
          node_id: session.nodeId || null,
          seq: session.nextSeq,
          hw_ts_us: stamp.us,
          kind: 'keyup',
          payload: {
            clock_source: stamp.source,
            key: key,
            code: code,
            is_composing: isComposing,
            modifiers: modifiers,
            typing_key: typing,
            dwell_us: dwell,
          },
        })
        session.nextSeq += 1
      }

      const handleCompositionStart = () => {
        composingRef.current = true
        timingRef.current = { held: {}, last: null }
      }
      const handleCompositionEnd = () => {
        composingRef.current = false
        timingRef.current = { held: {}, last: null }
      }

      useEffect(() => {
        mountedRef.current = true
        const timer = setInterval(() => {
          const session = sessionRef.current
          if (session && session.events.length > 0) void flushRef.current('interval', { refresh: true })
        }, PULSE_INTERVAL_MS)
        return () => {
          clearInterval(timer)
          mountedRef.current = false
          const session = sessionRef.current
          if (session && session.events.length > 0) void flushRef.current('detach')
        }
      }, [])

      useEffect(() => {
        const node = textareaRef.current
        if (node && typeof node.focus === 'function') {
          try { node.focus({ preventScroll: true }) } catch (err) {
            try { node.focus() } catch (ignored) { /* focus is best-effort */ }
          }
        }
      }, [focusNonce])

      const submit = async () => {
        if (busy) return
        const text = draft
        if (text.trim() === '') {
          setError('Write something first.')
          return
        }
        const session = sessionRef.current
        setBusy(true)
        setError(null)
        try {
          if (session.docId) {
            // Make sure the reply composer always has at least one canonical batch in the
            // vault before createPost, even when the user only pasted or clicked Post.
            const forceFlush = session.batches === 0 || session.events.length > 0
            const flushed = await flushPulse('manual', { force: forceFlush })
            if (!flushed) {
              if (mountedRef.current) {
                setError('Pulse data could not be saved, so this post was not sent. ' + (session.lastError || 'Try again.'))
              }
              return
            }
          }
          const created = await callHost('createPost', { parent_post_id: parentId === null ? null : parentId, text: text })
          const postId = created && typeof created.post_id === 'string' ? created.post_id : null
          if (!postId) throw new Error('The Stet host did not return the new post id.')
          let warning = null
          if (!session.docId) {
            // New root: the post did not exist while typing, so bind the buffered pulse
            // session to it now, then flush the first canonical batch.
            let anchor = null
            try {
              const fresh = normalizeState(await callHost('state', {}))
              const match = fresh.posts.find((candidate) => candidate.post_id === postId)
              anchor = firstNodeId(match)
            } catch (err) {
              anchor = null
            }
            session.docId = postId
            if (anchor) session.nodeId = anchor
            for (const event of session.events) {
              event.doc_id = postId
              event.node_id = session.nodeId || null
            }
            // A new root had no post to attach to while typing, so its first batch is
            // always sent here (an empty event list is still a canonical batch).
            const flushed = await flushPulse('manual', { force: true })
            if (!flushed) warning = session.lastError || 'The pulse batch was rejected.'
          }
          onPosted(postId, warning)
        } catch (err) {
          if (mountedRef.current) setError(errorMessage(err))
        } finally {
          if (mountedRef.current) setBusy(false)
        }
      }

      const pulseStat = pulseError
        ? 'Pulse not saved \u2014 ' + pulseError
        : pulseInfo.captured === 0
          ? 'Pulse ready \u00b7 only this composer records keystrokes'
          : 'Pulse live \u00b7 ' + pulseInfo.captured + ' ' + (pulseInfo.captured === 1 ? 'event' : 'events') +
            ' \u00b7 ' + pulseInfo.batches + ' ' + (pulseInfo.batches === 1 ? 'batch' : 'batches') + ' sent' +
            (pulseInfo.pending > 0 ? ' \u00b7 ' + pulseInfo.pending + ' pending' : '')

      const isRoot = parentId === null

      return h('form', {
        className: 'stet-composer',
        'data-stet-composer': isRoot ? 'new-thread' : parentId,
        onSubmit: (event) => {
          event.preventDefault()
          void submit()
        },
      },
        h('label', { className: 'stet-composerLabel', htmlFor: inputId }, isRoot ? 'New thread' : 'Reply to this post'),
        h('p', { className: 'stet-composerHint', id: inputId + '-hint' },
          isRoot
            ? 'Your first pulse batch is attached to the new root once it exists.'
            : 'Keystroke timing is recorded only while this composer is open; it is stored with the post you are replying to.'),
        h('textarea', {
          id: inputId,
          ref: textareaRef,
          className: 'stet-textarea',
          value: draft,
          rows: 4,
          disabled: busy,
          placeholder: isRoot ? 'Write the first post\u2026' : 'Write a reply\u2026',
          'aria-describedby': inputId + '-hint',
          onChange: (event) => onDraftChange(event.target.value),
          onKeyDown: handleKeyDown,
          onKeyUp: handleKeyUp,
          onCompositionStart: handleCompositionStart,
          onCompositionEnd: handleCompositionEnd,
          onBlur: () => {
            // A focus break is a timing break: the next typing key starts with flight null.
            timingRef.current = { held: {}, last: null }
            const session = sessionRef.current
            if (session && session.events.length > 0) void flushPulse('blur', { refresh: true })
          },
        }),
        h('div', { className: 'stet-composerBar' },
          h('span', {
            className: 'stet-pulseStat',
            role: 'status',
            'aria-live': 'polite',
            'data-stet-pulse-error': pulseError ? 'true' : 'false',
          }, pulseStat),
          h('div', { className: 'stet-composerButtons' },
            h('button', {
              type: 'button',
              className: 'stet-btn',
              disabled: busy,
              onClick: () => onCancel(composerKey),
            }, 'Cancel'),
            h('button', {
              type: 'submit',
              className: 'stet-btn stet-btnPrimary',
              disabled: busy || draft.trim() === '',
            }, busy ? 'Posting\u2026' : 'Post'))),
        error ? h('p', { className: 'stet-composerError', role: 'alert' }, error) : null)
    }

    /* ------------------------------------------------------------------- post */

    function PostNode({ post, depth, path }) {
      const ctx = useContext(StetContext)
      const postId = post.post_id
      const trail = path || EMPTY_SET
      if (trail.has(postId)) return null

      const nextTrail = new Set(trail)
      nextTrail.add(postId)
      const childDepth = (depth || 0) + 1
      const children = ctx.forest.childrenById.get(postId) || EMPTY
      const pruned = post.visibility === 'pruned'
      const vaultOnly = post.vault_only === true || post.vault_only === 1
      const created = formatCreatedAt(post.created_at)
      const flairs = collectFlairs(ctx.edgesByPost.get(postId), postId)
      const composerHere = !ctx.readerMode && ctx.composerTarget === postId
      const busy = ctx.pending !== null
      const pendingKind = busy && ctx.pending.postId === postId ? ctx.pending.kind : null

      let body
      if (pruned) {
        body = h('div', { className: 'stet-stub', role: 'note' },
          h('span', { className: 'stet-stubMark', 'aria-hidden': true }, '\u25b8'),
          h('span', null, 'Pruned post. Its replies remain below.'))
      } else {
        const source = postMarkdown(post)
        body = source.trim() === ''
          ? h('p', { className: 'stet-emptyBody' }, 'Empty post.')
          : h('div', { className: 'stet-postBody' }, h(Markdown, { text: source }))
      }

      return h('li', { className: 'stet-postItem', 'data-post-id': postId },
        h('article', {
          className: 'stet-post' +
            (pruned ? ' stet-post--pruned' : '') +
            (ctx.revealId === postId ? ' stet-post--revealed' : ''),
          'data-depth': depth || 0,
          tabIndex: -1,
          ref: (node) => ctx.registerPostRef(postId, node),
        },
          h('header', { className: 'stet-postMeta' },
            h('span', { className: 'stet-author', title: post.author_pubkey ? String(post.author_pubkey) : undefined },
              shortKey(post.author_pubkey)),
            created ? h('time', { className: 'stet-time', dateTime: created.dateTime, title: created.dateTime }, created.label) : null,
            typeof post.board === 'string' && post.board ? h('span', { className: 'stet-board' }, post.board) : null,
            vaultOnly ? h('span', { className: 'stet-badge' }, 'vault only') : null,
            pruned ? h('span', { className: 'stet-badge' }, 'pruned') : null),
          body,
          flairs.length > 0
            ? h('ul', { className: 'stet-flairs', 'aria-label': 'Associative edges' },
              flairs.map((flair) => h('li', { key: flair.key },
                h('span', {
                  className: 'stet-flair',
                  title: flair.rationale || undefined,
                  'data-edge-type': flair.type,
                  'data-edge-status': flair.status,
                },
                  h('span', { className: 'stet-flairGlyph', 'aria-hidden': true }, flair.glyph),
                  h('span', { className: 'stet-flairType' }, flair.type),
                  flair.status === 'canon'
                    ? null
                    : h('span', { className: 'stet-flairStatus' }, flair.status)))))
            : null,
          !ctx.readerMode
            ? h('div', { className: 'stet-actions' },
              h('button', {
                type: 'button',
                className: 'stet-btn stet-btnQuiet',
                disabled: busy,
                onClick: () => ctx.openComposer(postId),
              }, 'Reply'),
              h('button', {
                type: 'button',
                className: 'stet-btn stet-btnQuiet',
                disabled: busy,
                onClick: () => ctx.cueTurn(postId),
              }, pendingKind === 'cue' ? 'Cueing\u2026' : 'Cue Turn'),
              pruned ? null : h('button', {
                type: 'button',
                className: 'stet-btn stet-btnQuiet',
                disabled: busy,
                onClick: () => ctx.prunePost(postId),
              }, pendingKind === 'prune' ? 'Pruning\u2026' : 'Prune'))
            : null,
          composerHere
            ? h(Composer, {
              composerKey: postId,
              parentId: postId,
              docId: postId,
              nodeId: firstNodeId(post),
              draft: ctx.drafts[postId] || '',
              focusNonce: ctx.focusNonce,
              onDraftChange: (value) => ctx.updateDraft(postId, value),
              onCancel: () => ctx.closeComposer(postId),
              onPosted: (createdId, warning) => ctx.finishPosting(postId, createdId, warning),
              onPulseIngested: ctx.onPulseIngested,
            })
            : null,
          children.length > 0
            ? h('ol', { className: 'stet-children', role: 'list' },
              children.map((child) => h(PostNode, { key: child.post_id, post: child, depth: childDepth, path: nextTrail })))
            : null))
    }

    /* ------------------------------------------------------------------- page */

    function StetPage() {
      const [state, setState] = useState(null)
      const [loading, setLoading] = useState(true)
      const [refreshing, setRefreshing] = useState(false)
      const [loadError, setLoadError] = useState(null)
      const [notice, setNotice] = useState(null)
      const [actionError, setActionError] = useState(null)
      const [pending, setPending] = useState(null)
      const [readerMode, setReaderMode] = useState(false)
      const [composerTarget, setComposerTarget] = useState(undefined)
      const [drafts, setDrafts] = useState({})
      const [focusNonce, setFocusNonce] = useState(0)
      const [revealId, setRevealId] = useState(null)
      const requestSeq = useRef(0)
      const alive = useRef(true)
      const postRefs = useRef(new Map())

      const loadState = useCallback(async (silent) => {
        const seq = (requestSeq.current += 1)
        if (!silent) setRefreshing(true)
        try {
          const value = await callHost('state', {})
          if (!alive.current || seq !== requestSeq.current) return false
          const next = normalizeState(value)
          setState(next)
          setLoadError(null)
          setLoading(false)
          return true
        } catch (err) {
          if (!alive.current || seq !== requestSeq.current) return false
          setLoadError(errorMessage(err))
          setLoading(false)
          return false
        } finally {
          if (alive.current && seq === requestSeq.current) setRefreshing(false)
        }
      }, [])

      useEffect(() => {
        alive.current = true
        void loadState(false)
        return () => {
          alive.current = false
          requestSeq.current += 1
        }
      }, [loadState])

      const registerPostRef = useCallback((postId, node) => {
        if (node) postRefs.current.set(postId, node)
        else postRefs.current.delete(postId)
      }, [])

      useEffect(() => {
        if (!revealId) return undefined
        const node = postRefs.current.get(revealId)
        if (!node) return undefined
        let reduce = false
        try {
          reduce = typeof window !== 'undefined' && typeof window.matchMedia === 'function' &&
            window.matchMedia('(prefers-reduced-motion: reduce)').matches
        } catch (err) {
          reduce = false
        }
        if (typeof node.scrollIntoView === 'function') {
          try { node.scrollIntoView({ block: 'center', behavior: reduce ? 'auto' : 'smooth' }) } catch (err) { /* ignore */ }
        }
        if (typeof node.focus === 'function') {
          try { node.focus({ preventScroll: true }) } catch (err) { /* ignore */ }
        }
        const timer = setTimeout(() => {
          setRevealId((current) => (current === revealId ? null : current))
        }, 3600)
        return () => clearTimeout(timer)
      }, [revealId, state])

      const toggleReader = useCallback(() => setReaderMode((value) => !value), [])

      const updateDraft = useCallback((key, value) => {
        setDrafts((previous) => ({ ...previous, [key]: value }))
      }, [])

      const openComposer = useCallback((target) => {
        setComposerTarget(target)
        setFocusNonce((value) => value + 1)
        setActionError(null)
      }, [])

      const closeComposer = useCallback((key) => {
        setComposerTarget(undefined)
        setDrafts((previous) => {
          if (key === null || !(key in previous)) return previous
          const next = { ...previous }
          delete next[key]
          return next
        })
      }, [])

      const finishPosting = useCallback(async (key, postId, warning) => {
        setComposerTarget(undefined)
        setDrafts((previous) => {
          if (key === null || !(key in previous)) return previous
          const next = { ...previous }
          delete next[key]
          return next
        })
        if (warning) setNotice('The post was created, but its pulse batch was not saved: ' + warning)
        if (postId) setRevealId(postId)
        if (postId) await loadState(true)
      }, [loadState])

      const prunePost = useCallback(async (postId) => {
        if (pending) return
        setPending({ kind: 'prune', postId: postId })
        setActionError(null)
        setNotice(null)
        try {
          await callHost('prunePost', { post_id: postId })
          await loadState(true)
        } catch (err) {
          setActionError('Could not prune this post: ' + errorMessage(err))
        } finally {
          setPending(null)
        }
      }, [pending, loadState])

      const cueTurn = useCallback(async (postId) => {
        if (pending) return
        setPending({ kind: 'cue', postId: postId })
        setActionError(null)
        setNotice(null)
        try {
          const created = await callHost('cueTurn', { post_id: postId })
          const childId = created && typeof created.post_id === 'string' ? created.post_id : null
          await loadState(true)
          if (childId) setRevealId(childId)
        } catch (err) {
          setActionError('Could not cue a turn: ' + errorMessage(err))
        } finally {
          setPending(null)
        }
      }, [pending, loadState])

      const handlePulseIngested = useCallback(() => { void loadState(true) }, [loadState])

      const posts = state ? state.posts : EMPTY
      const edges = state ? state.edges : EMPTY
      const bursts = state ? state.bursts : EMPTY
      const forest = useMemo(() => buildForest(posts), [posts])
      const edgesByPost = useMemo(() => groupEdges(edges), [edges])
      const last = useMemo(() => lastBurst(bursts), [bursts])
      const composerKey = composerTarget === undefined ? null : composerTarget === null ? ROOT_KEY : composerTarget

      const contextValue = {
        readerMode: readerMode,
        composerTarget: composerTarget,
        drafts: drafts,
        focusNonce: focusNonce,
        pending: pending,
        revealId: revealId,
        forest: forest,
        edgesByPost: edgesByPost,
        registerPostRef: registerPostRef,
        openComposer: openComposer,
        closeComposer: closeComposer,
        updateDraft: updateDraft,
        finishPosting: finishPosting,
        prunePost: prunePost,
        cueTurn: cueTurn,
        onPulseIngested: handlePulseIngested,
      }

      let content
      if (!state) {
        if (loading) {
          content = h('div', { className: 'stet-empty', 'data-stet-loading': '' },
            h('p', { className: 'stet-emptyTitle' }, 'Loading thread\u2026'),
            h('p', { className: 'stet-emptyText' }, 'Reading the local vault through the DSH host.'))
        } else {
          content = h('div', { className: 'stet-empty', role: 'alert' },
            h('p', { className: 'stet-emptyTitle' }, 'Stet is not connected'),
            h('p', { className: 'stet-emptyText' }, loadError || 'The Stet host route did not respond.'),
            h('button', {
              type: 'button',
              className: 'stet-btn stet-btnPrimary',
              disabled: refreshing,
              onClick: () => { void loadState(false) },
            }, refreshing ? 'Retrying\u2026' : 'Retry'))
        }
      } else if (posts.length === 0) {
        content = h('div', { className: 'stet-empty' },
          h('p', { className: 'stet-emptyTitle' }, 'No posts yet'),
          h('p', { className: 'stet-emptyText' },
            'Start a thread. Replies nest under the post they answer; pruning hides a body but keeps its replies in place.'),
          readerMode
            ? null
            : h('button', {
              type: 'button',
              className: 'stet-btn stet-btnPrimary',
              onClick: () => openComposer(null),
            }, 'New thread'))
      } else {
        content = h('ol', { className: 'stet-thread', 'aria-label': 'Thread' },
          forest.roots.map((post) => h(PostNode, { key: post.post_id, post: post, depth: 0 })))
      }

      const newThreadComposer = !readerMode && composerTarget === null
        ? h(Composer, {
          composerKey: ROOT_KEY,
          parentId: null,
          docId: null,
          nodeId: null,
          draft: drafts[ROOT_KEY] || '',
          focusNonce: focusNonce,
          onDraftChange: (value) => updateDraft(ROOT_KEY, value),
          onCancel: () => closeComposer(ROOT_KEY),
          onPosted: (createdId, warning) => finishPosting(ROOT_KEY, createdId, warning),
          onPulseIngested: handlePulseIngested,
        })
        : null

      const burstLabel = bursts.length === 0
        ? '0 bursts'
        : bursts.length + ' ' + (bursts.length === 1 ? 'burst' : 'bursts') +
          ' \u00b7 last ' + (last && last.close_reason ? String(last.close_reason) : 'unknown')

      const dismissButton = (clear) => h('button', {
        type: 'button',
        className: 'stet-btn stet-btnQuiet',
        'aria-label': 'Dismiss message',
        onClick: clear,
      }, 'Dismiss')

      return h(StetContext.Provider, { value: contextValue },
        h('section', {
          className: 'stet-page' + (readerMode ? ' stet-page--reader' : ''),
          'data-stet-page': '',
          'aria-label': 'Stet',
        },
          h('style', null, CSS),
          h('div', { className: 'stet-shell' },
            h('header', { className: 'stet-header' },
              h('div', { className: 'stet-heading' },
                h('p', { className: 'stet-eyebrow' }, 'Local writing thread'),
                h('h1', { className: 'stet-title' }, 'Stet')),
              h('div', { className: 'stet-headerActions' },
                h('button', {
                  type: 'button',
                  className: 'stet-btn',
                  disabled: refreshing,
                  onClick: () => { void loadState(false) },
                  'aria-label': 'Refresh thread',
                }, refreshing ? 'Refreshing\u2026' : 'Refresh'),
                h('button', {
                  type: 'button',
                  className: 'stet-btn',
                  'aria-pressed': readerMode,
                  onClick: toggleReader,
                  title: 'Hide editing controls and center a comfortable reading column',
                }, 'Reader mode'),
                readerMode
                  ? null
                  : h('button', {
                    type: 'button',
                    className: 'stet-btn stet-btnPrimary',
                    onClick: () => openComposer(null),
                  }, 'New thread'))),
            state
              ? h('div', { className: 'stet-statusBar' },
                h('span', null, posts.length + ' ' + (posts.length === 1 ? 'post' : 'posts')),
                h('span', {
                  'data-stet-burst-count': bursts.length,
                  'data-stet-burst-last': last && last.close_reason ? String(last.close_reason) : undefined,
                }, burstLabel),
                state.author_pubkey
                  ? h('span', { className: 'stet-statusAuthor', title: state.author_pubkey },
                    'author ' + shortKey(state.author_pubkey))
                  : null,
                refreshing ? h('span', { role: 'status' }, 'refreshing\u2026') : null)
              : null,
            loadError && state
              ? h('div', { className: 'stet-alert', role: 'alert' },
                h('span', { className: 'stet-alertText' }, 'Could not refresh the thread: ' + loadError),
                h('button', {
                  type: 'button',
                  className: 'stet-btn stet-btnQuiet',
                  onClick: () => { void loadState(false) },
                }, 'Retry'))
              : null,
            notice
              ? h('div', { className: 'stet-notice', role: 'status' },
                h('span', null, notice),
                dismissButton(() => setNotice(null)))
              : null,
            actionError
              ? h('div', { className: 'stet-alert', role: 'alert' },
                h('span', { className: 'stet-alertText' }, actionError),
                dismissButton(() => setActionError(null)))
              : null,
            newThreadComposer,
            content))
      )
    }

    /* ------------------------------------------------------------------- icon */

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
        }),
        h('path', {
          d: 'M15.4 13.5v4.8l1.35-1.35 1.35 1.35v-4.8',
          stroke: 'currentColor', strokeWidth: 1.3, strokeLinecap: 'round', strokeLinejoin: 'round',
        }))
    }

    /* ------------------------------------------------------------------ styles */

    const CSS = `
.stet-page { box-sizing: border-box; flex: 1 1 auto; min-height: 0; height: 100%; overflow-y: auto; background: var(--dsw-alias-bg-base); color: var(--dsw-alias-label-primary); }
.stet-shell { box-sizing: border-box; max-width: 780px; margin: 0 auto; padding: 30px clamp(18px, 4vw, 36px) 72px; min-height: 100%; }
[data-platform="darwin"] .stet-shell { padding-top: calc(30px + var(--dsh-frame-top-clearance, 0px)); }
.stet-header { display: flex; align-items: flex-start; justify-content: space-between; gap: 14px 20px; flex-wrap: wrap; }
.stet-eyebrow { margin: 0 0 2px; font-size: 10.5px; line-height: 16px; font-weight: 600; letter-spacing: .14em; text-transform: uppercase; color: var(--dsw-alias-label-tertiary); }
.stet-title { margin: 0; font-size: 24px; line-height: 32px; font-weight: 600; letter-spacing: -.015em; }
.stet-headerActions { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
.stet-btn { box-sizing: border-box; display: inline-flex; align-items: center; justify-content: center; gap: 4px; height: 30px; padding: 0 12px; border: 0; border-radius: var(--dsw-radius-md, 8px); background: transparent; color: var(--dsw-alias-label-primary); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); font: inherit; font-size: 13px; line-height: 20px; cursor: pointer; white-space: nowrap; }
.stet-btn:focus-visible { outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: 2px; }
.stet-btn:disabled { opacity: .45; cursor: not-allowed; }
@media (hover: hover) { .stet-btn:hover:not(:disabled) { background: var(--dsw-alias-interactive-bg-hover); } }
.stet-btnPrimary { background: var(--dsw-alias-button-primary-fill); color: var(--dsw-alias-label-primary-foreground); box-shadow: none; }
@media (hover: hover) { .stet-btnPrimary:hover:not(:disabled) { background: var(--dsw-alias-button-primary-hover); } }
.stet-btnQuiet { height: 26px; padding: 0 8px; font-size: 12px; line-height: 18px; color: var(--dsw-alias-label-secondary); box-shadow: none; }
@media (hover: hover) { .stet-btnQuiet:hover:not(:disabled) { color: var(--dsw-alias-label-primary); } }
.stet-btn[aria-pressed="true"] { background: var(--dsw-alias-interactive-bg-hover); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); }
.stet-statusBar { display: flex; align-items: center; flex-wrap: wrap; gap: 4px 14px; margin-top: 12px; color: var(--dsw-alias-label-tertiary); font-size: 12px; line-height: 18px; font-variant-numeric: tabular-nums; }
.stet-statusAuthor { font-family: var(--dsw-font-mono, ui-monospace, SFMono-Regular, Menlo, monospace); font-size: 11px; }
.stet-alert, .stet-notice { display: flex; align-items: flex-start; justify-content: space-between; gap: 10px; margin-top: 14px; padding: 9px 12px; border-radius: var(--dsw-radius-md, 8px); background: var(--dsw-alias-bg-layer-1); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l1); font-size: 12.5px; line-height: 19px; }
.stet-alert { color: var(--dsw-alias-state-error-primary); box-shadow: inset 0 0 0 .5px var(--dsw-alias-state-error-primary); }
.stet-alertText { min-width: 0; overflow-wrap: anywhere; }
.stet-alert .stet-btn, .stet-notice .stet-btn { flex: none; }
.stet-thread { list-style: none; margin: 10px 0 0; padding: 0; }
.stet-postItem { list-style: none; min-width: 0; }
.stet-thread > .stet-postItem + .stet-postItem { border-top: .5px solid var(--dsw-alias-border-l1); margin-top: 4px; }
.stet-post { padding: 16px 0 4px; border-radius: var(--dsw-radius-md, 8px); }
.stet-post:focus-visible { outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: 4px; }
.stet-post--revealed { animation: stetFlash 1.4s ease-out; }
@keyframes stetFlash { 0% { box-shadow: 0 0 0 4px color-mix(in srgb, var(--dsw-alias-state-business-primary) 30%, transparent); } 100% { box-shadow: 0 0 0 4px transparent; } }
@media (prefers-reduced-motion: reduce) { .stet-post--revealed { animation: none; outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: 3px; } }
.stet-postMeta { display: flex; align-items: center; flex-wrap: wrap; gap: 4px 8px; color: var(--dsw-alias-label-tertiary); font-size: 12px; line-height: 18px; }
.stet-author { color: var(--dsw-alias-label-secondary); font-family: var(--dsw-font-mono, ui-monospace, SFMono-Regular, Menlo, monospace); font-size: 11px; font-weight: 600; }
.stet-time { white-space: nowrap; }
.stet-board { color: var(--dsw-alias-label-tertiary); }
.stet-badge { display: inline-flex; align-items: center; height: 18px; padding: 0 7px; border-radius: 999px; box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); color: var(--dsw-alias-label-tertiary); font-size: 10.5px; line-height: 1; white-space: nowrap; }
.stet-postBody { margin-top: 8px; font-size: 14.5px; line-height: 1.65; overflow-wrap: anywhere; }
.stet-emptyBody { margin: 8px 0 0; color: var(--dsw-alias-label-tertiary); font-size: 13px; font-style: italic; }
.stet-stub { display: flex; align-items: center; gap: 8px; margin-top: 10px; padding: 8px 12px; border-radius: var(--dsw-radius-md, 8px); background: var(--dsw-alias-bg-layer-1); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); color: var(--dsw-alias-label-tertiary); font-size: 12.5px; line-height: 18px; }
.stet-stubMark { color: var(--dsw-alias-label-tertiary); }
.stet-md > :first-child { margin-top: 0; }
.stet-md > :last-child { margin-bottom: 0; }
.stet-mdHeading { margin: 1em 0 .4em; font-weight: 600; line-height: 1.35; letter-spacing: -.005em; }
.stet-md h1, .stet-mdHeading:first-child { font-size: 1.45em; }
.stet-md h2 { font-size: 1.25em; }
.stet-md h3 { font-size: 1.12em; }
.stet-md h4, .stet-md h5, .stet-md h6 { font-size: 1em; }
.stet-mdP { margin: 0 0 .75em; }
.stet-mdList { margin: .35em 0 .8em; padding-left: 1.45em; }
.stet-mdList li { margin: .2em 0; }
.stet-mdCode { padding: .08em .35em; border-radius: 4px; background: var(--dsw-alias-markdown-inline-code, var(--dsw-alias-bg-layer-2)); font-family: var(--dsw-font-mono, ui-monospace, SFMono-Regular, Menlo, monospace); font-size: .9em; }
.stet-mdPre { margin: .7em 0; padding: 12px 14px; overflow-x: auto; border-radius: var(--dsw-radius-md, 8px); background: var(--dsw-alias-markdown-code-block, var(--dsw-alias-bg-layer-2)); font-size: 12.5px; line-height: 1.55; }
.stet-mdPre code { padding: 0; background: none; font-size: inherit; font-family: var(--dsw-font-mono, ui-monospace, SFMono-Regular, Menlo, monospace); }
.stet-mdQuote { margin: .7em 0; padding: 2px 0 2px 14px; border-left: 2px solid var(--dsw-alias-border-l2); color: var(--dsw-alias-label-secondary); }
.stet-mdHr { height: 0; margin: 1em 0; border: 0; border-top: .5px solid var(--dsw-alias-border-l2); }
.stet-md a { color: var(--dsw-alias-link, var(--dsw-alias-state-business-primary)); text-decoration: underline; text-underline-offset: 2px; }
.stet-flairs { display: flex; flex-wrap: wrap; gap: 6px; margin: 10px 0 0; padding: 0; list-style: none; }
.stet-flair { display: inline-flex; align-items: center; gap: 4px; max-width: 100%; padding: 1px 8px; border-radius: 999px; background: var(--dsw-alias-bg-layer-1); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l1); color: var(--dsw-alias-label-secondary); font-size: 11px; line-height: 17px; }
.stet-flairGlyph { color: var(--dsw-alias-label-tertiary); font-size: 10px; }
.stet-flairStatus { color: var(--dsw-alias-label-tertiary); font-size: 10px; }
.stet-actions { display: flex; align-items: center; flex-wrap: wrap; gap: 0; margin: 5px 0 0 -8px; }
.stet-composer { margin: 12px 0 6px; padding: 12px 14px; border-radius: var(--dsw-radius-lg, 12px); background: var(--dsw-alias-bg-layer-1); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l1); }
.stet-composerLabel { display: block; margin: 0 0 2px; color: var(--dsw-alias-label-primary); font-size: 13px; font-weight: 600; line-height: 20px; }
.stet-composerHint { margin: 0 0 8px; color: var(--dsw-alias-label-tertiary); font-size: 11.5px; line-height: 17px; }
.stet-textarea { box-sizing: border-box; display: block; width: 100%; min-height: 96px; resize: vertical; padding: 10px 12px; border: 0; border-radius: var(--dsw-radius-md, 8px); background: var(--dsw-alias-bg-base); color: var(--dsw-alias-label-primary); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); font: inherit; font-size: 14px; line-height: 22px; }
.stet-textarea::placeholder { color: var(--dsw-alias-label-tertiary); }
.stet-textarea:focus { outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: -1px; }
.stet-textarea:disabled { opacity: .6; }
.stet-composerBar { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 8px 10px; margin-top: 8px; }
.stet-pulseStat { min-width: 0; color: var(--dsw-alias-label-tertiary); font-size: 11px; line-height: 17px; font-variant-numeric: tabular-nums; overflow-wrap: anywhere; }
.stet-pulseStat[data-stet-pulse-error="true"] { color: var(--dsw-alias-state-error-primary); }
.stet-composerButtons { display: flex; align-items: center; gap: 6px; margin-left: auto; }
.stet-composerError { margin: 8px 0 0; color: var(--dsw-alias-state-error-primary); font-size: 12px; line-height: 18px; overflow-wrap: anywhere; }
.stet-children { list-style: none; margin: 4px 0 0 1px; padding: 0 0 0 18px; border-left: .5px solid var(--dsw-alias-border-l1); }
.stet-empty { margin-top: 26px; padding: 26px 22px; border-radius: var(--dsw-radius-lg, 12px); background: var(--dsw-alias-bg-layer-1); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l1); text-align: center; }
.stet-emptyTitle { margin: 0 0 4px; color: var(--dsw-alias-label-primary); font-size: 15px; font-weight: 600; line-height: 22px; }
.stet-emptyText { max-width: 430px; margin: 0 auto 14px; color: var(--dsw-alias-label-secondary); font-size: 13px; line-height: 20px; overflow-wrap: anywhere; }
.stet-page--reader .stet-shell { max-width: 660px; }
.stet-page--reader .stet-postBody { font-size: 16px; line-height: 1.78; }
.stet-page--reader .stet-post { padding-top: 22px; }
.stet-page--reader .stet-thread { margin-top: 20px; }
@media (max-width: 640px) {
  .stet-shell { padding: 22px 14px 56px; }
  .stet-children { padding-left: 12px; }
  .stet-headerActions { width: 100%; }
}
`

    /* --------------------------------------------------------------- lifetime */

    const plugin = {
      inject: ['slots'],
      apply(ctx) {
        ctx.slots.inject('main', () => ctx.slots.register({
          name: 'main',
          key: PANEL_ID,
        }, StetPage))
        ctx.slots.inject('sidebar.panellist', () => ctx.slots.register({
          name: 'sidebar.panellist',
          id: PANEL_ID,
          order: 60,
          label: 'Stet',
        }, StetNavIcon))
      },
    }

    if (typeof window !== 'undefined' && window.__DSH_STET_TEST__ === true) {
      plugin.__test = {
        Markdown: Markdown,
        parseMarkdown: parseMarkdown,
        buildForest: buildForest,
        groupEdges: groupEdges,
        collectFlairs: collectFlairs,
        normalizeState: normalizeState,
        firstNodeId: firstNodeId,
        postMarkdown: postMarkdown,
        lastBurst: lastBurst,
        safeHref: safeHref,
        callHost: callHost,
      }
    }

    return plugin
  },
})
