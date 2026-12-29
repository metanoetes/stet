import { attachPromptTrace, createComposer, mountV8EssayEditor } from './composer.js'
import { installCjkDomObserver } from './cjk/cjk-dom.js'
import { createEssayController, selectEssayComposer } from './essay-model.js'
import { createEssayUi } from './essay-ui.js'
import { createHeadModeStore, HEAD_MODE_V8, HEAD_MODE_V7 } from './head-mode.js'
import {
  STET_DRAFT_TAB_ID,
  STET_DRAFT_TAB_KIND,
  createV8Palette,
  makeDraftTabKey,
} from './v8-palette.js'
import { createV8FieldPanel } from './v8-panel.js'

// The Stet UI plugin factory. The build wraps this in the DSH browser module-loader envelope;
// React is always the Host's own require('react') instance (see src/client.js).
export function createPlugin(React, runtimeOptions = {}) {
  const h = React.createElement
  const { useState, useEffect, useCallback, useMemo, useRef, useContext } = React
  // Which head this plugin shows (see head-mode.js). `unknown` until the synced Config or the
  // /api/stet-v8 probe decides; the root panel renders a neutral shell meanwhile so neither
  // head ever fires its first request against the other head's vault file.
  const headMode = createHeadModeStore()
  const v8Palette = createV8Palette(React, {
    mountEditor: mountV8EssayEditor,
    attachPromptTrace,
    resolveReactDom: runtimeOptions.resolveReactDom,
    createPortal: runtimeOptions.createPortal,
  })
  let openDraftFromConsole = null
  const V8FieldPage = createV8FieldPanel(React, {
    paletteStore: v8Palette.paletteStore,
    onOpenInPalette: (docId) => {
      if (typeof openDraftFromConsole === 'function') openDraftFromConsole(docId)
    },
  })

    const PANEL_ID = 'stet'
    const API_URL = '/api/stet'
    const ROOT_KEY = '\u0000new-thread'
    const EDIT_KEY_PREFIX = '\u0000edit:'
    // The board every imported DSH prompt/response lives on (store `DSH_BOARD`, `host/dsh-import.js`).
    const DSH_BOARD = 'dsh'
    const EMPTY = []
    const EMPTY_SET = new Set()
    const ACTIVE_PROFILE_OPTIONS = [
      ['summoned', 'Summoned'],
      ['drafting', 'Drafting'],
      ['revising', 'Revising'],
    ]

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

    /** Whether a post belongs to the DSH import board. */
    function isDshBoardPost(post) {
      return !!post && typeof post === 'object' && post.board === DSH_BOARD
    }

    /**
     * The posts shown in the main Stet thread: everything except the DSH import board. Imported DSH
     * prompts/responses are the model's conversation; they stay in `state` (and the lenses) and will
     * get their own lens later, but must not clutter the author's thread now.
     */
    function threadPosts(posts) {
      return asArray(posts).filter((post) => !isDshBoardPost(post))
    }

    function normalizeState(value) {
      if (!value || typeof value !== 'object' || Array.isArray(value)) {
        throw new Error('The Stet host returned an unexpected state.')
      }
      return {
        author_pubkey: typeof value.author_pubkey === 'string' ? value.author_pubkey : null,
        active_profile: typeof value.active_profile === 'string' ? value.active_profile : 'summoned',
        posts: asArray(value.posts).filter((post) => post && typeof post === 'object' && typeof post.post_id === 'string'),
        edges: asArray(value.edges).filter((edge) => edge && typeof edge === 'object'),
        bursts: asArray(value.bursts).filter((burst) => burst && typeof burst === 'object'),
        cards: asArray(value.cards).filter((card) =>
          card && typeof card === 'object' && typeof card.card_id === 'string' && typeof card.post_id === 'string'),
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

    /** A short accessible label for a document tab, derived from the post's rendered text. */
    function docTitle(post) {
      const source = postMarkdown(post || {})
      const firstLine = source.split('\n').map((line) => line.trim()).find((line) => line !== '') || ''
      const plain = firstLine
        .replace(/^#{1,6}\s*/, '')
        .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
        .replace(/[*_`~]/g, '')
        .trim()
      if (plain) return plain.length > 36 ? plain.slice(0, 35) + '\u2026' : plain
      if (post && typeof post.post_id === 'string' && post.post_id) return 'Untitled ' + shortKey(post.post_id)
      return 'Untitled document'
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

    /** First node id of a post in a fresh state read; used to anchor a new root's buffered pulse. */
    async function firstNodeOfPost(postId) {
      try {
        const fresh = normalizeState(await callHost('state', {}))
        const match = fresh.posts.find((post) => post.post_id === postId)
        return firstNodeId(match)
      } catch (err) {
        return null
      }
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

    /* --------------------------------------------------------------- composer */

    const composerBridge = createComposer(React, {
      callHost: callHost,
      errorMessage: errorMessage,
      firstNodeOfPost: firstNodeOfPost,
    })
    const Composer = composerBridge.Composer

    /* ----------------------------------------------------------------- essay */

    // Essay mode: one Stet post per Markdown file, edited in place through a composer takeover.
    // The pending-interaction precedence sits BELOW the built-in approvals (0) and questions
    // (1, 2): larger values win, so those still take the column over this one.
    const ESSAY_PENDING_PRECEDENCE = -1
    // Chain entries are tried in ascending priority; this sits before the approval (1) entry and
    // elects only while the session's own pending interaction is the Essay one.
    const ESSAY_CHAIN_PRIORITY = 0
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
      const cards = ctx.cardsByPost ? (ctx.cardsByPost.get(postId) || EMPTY) : EMPTY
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
          !ctx.readerMode && cards.length > 0
            ? h(MarginCardList, { cards: cards })
            : null,
          !ctx.readerMode
            ? h('div', { className: 'stet-actions' },
              h('button', {
                type: 'button',
                className: 'stet-btn stet-btnQuiet',
                disabled: busy,
                onClick: () => ctx.openComposer(postId),
              }, 'Reply'),
              pruned ? null : h('button', {
                type: 'button',
                className: 'stet-btn stet-btnQuiet',
                disabled: busy,
                onClick: () => ctx.openDoc(postId),
                title: 'Open this post in a document tab',
              }, 'Open'),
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
              anchorIds: postNodes(post).map((node) => node.node_id).filter((id) => typeof id === 'string'),
              draft: ctx.drafts[postId] || '',
              focusNonce: ctx.focusNonce,
              onDraftChange: (value) => ctx.updateDraft(postId, value),
              onCancel: () => ctx.closeComposer(postId),
              onPosted: (createdId, warning) => ctx.finishPosting(postId, createdId, warning),
              onPulseIngested: ctx.onPulseIngested,
              docChoices: ctx.injectChoices,
            })
            : null,
          children.length > 0
            ? h('ol', { className: 'stet-children', role: 'list' },
              children.map((child) => h(PostNode, { key: child.post_id, post: child, depth: childDepth, path: nextTrail })))
            : null))
    }

    function MarginCardList({ cards }) {
      if (!cards || cards.length === 0) return null
      return h('section', {
        className: 'stet-marginCards',
        'aria-label': 'Suggested margin cards',
        'data-stet-margin-cards': cards.length,
      },
        h('div', { className: 'stet-marginCardsTitle' }, 'Margin cards'),
        h('ul', { className: 'stet-cardList' },
          cards.map((card) => h(MarginCardItem, { key: card.card_id, card: card }))))
    }

    function MarginCardItem({ card }) {
      const ctx = useContext(StetContext)
      const [editing, setEditing] = useState(false)
      const [modified, setModified] = useState('')
      const diff = card.diff && typeof card.diff === 'object' ? card.diff : null
      const inline = card.kind === 'inline_edit' && diff &&
        typeof diff.from === 'string' && typeof diff.to === 'string'
      const busy = ctx.pending !== null
      const pendingHere = busy && ctx.pending && ctx.pending.cardId === card.card_id
      const recipe = String(card.recipe || 'suggestion').replace(/_/g, ' ')
      const kind = card.kind === 'inline_edit' ? 'inline edit' : String(card.kind || 'comment').replace(/_/g, ' ')

      const openModify = () => {
        setModified(inline ? diff.to : '')
        setEditing(true)
      }
      const applyModify = async () => {
        const accepted = await ctx.acceptCard(card.card_id, modified)
        if (accepted) setEditing(false)
      }

      return h('li', {
        className: 'stet-card',
        'data-stet-card-id': card.card_id,
        'data-stet-card-status': card.status || 'proposed',
      },
        h('div', { className: 'stet-cardHead' },
          h('span', { className: 'stet-cardRecipe' }, recipe),
          h('span', { className: 'stet-cardKind' }, kind)),
        h('p', { className: 'stet-cardBody' }, card.body || ''),
        card.rationale
          ? h('p', { className: 'stet-cardRationale' }, card.rationale)
          : null,
        inline && !editing
          ? h('div', { className: 'stet-cardDiff' },
            h('span', { className: 'stet-cardDiffLabel' }, 'Current: '),
            h('q', null, diff.from),
            h('span', { className: 'stet-cardDiffArrow' }, ' \u2192 '),
            h('q', null, diff.to))
          : null,
        editing
          ? h('div', { className: 'stet-cardModify' },
            h('label', { className: 'stet-cardModifyLabel' },
              'Your text for this node'),
            h('textarea', {
              className: 'stet-cardTextarea',
              'aria-label': 'Your text for this node',
              rows: 4,
              value: modified,
              onInput: (event) => setModified(event.target.value),
            }),
            h('div', { className: 'stet-cardActions' },
              h('button', {
                type: 'button',
                className: 'stet-btn stet-btnPrimary',
                disabled: busy || modified === diff.from,
                onClick: () => { void applyModify() },
              }, pendingHere ? 'Applying\u2026' : 'Apply modification'),
              h('button', {
                type: 'button',
                className: 'stet-btn stet-btnQuiet',
                disabled: busy,
                onClick: () => setEditing(false),
              }, 'Cancel')))
          : h('div', { className: 'stet-cardActions' },
            inline
              ? h('button', {
                type: 'button',
                className: 'stet-btn stet-btnPrimary',
                disabled: busy,
                onClick: () => { void ctx.acceptCard(card.card_id) },
              }, pendingHere ? 'Accepting\u2026' : 'Accept')
              : null,
            inline
              ? h('button', {
                type: 'button',
                className: 'stet-btn stet-btnQuiet',
                disabled: busy,
                onClick: openModify,
              }, 'Modify')
              : null,
            h('button', {
              type: 'button',
              className: 'stet-btn stet-btnQuiet',
              disabled: busy,
              onClick: () => { void ctx.dismissCard(card.card_id) },
            }, pendingHere ? 'Dismissing\u2026' : 'Dismiss')))
    }

    /** Read-only lens over the associative `post_edges` graph. */
    function ArrowsLens({ posts, edges, onCreateEdge, onSetEdgeStatus, onVoteEdge, onFollowEdge, pending }) {
      const postById = useMemo(() => {
        const map = new Map()
        for (const post of asArray(posts)) {
          if (post && typeof post.post_id === 'string') map.set(post.post_id, post)
        }
        return map
      }, [posts])

      const arrows = useMemo(() => asArray(edges)
        .filter((edge) => edge && typeof edge === 'object')
        .map((edge) => ({
          id: typeof edge.edge_id === 'string' ? edge.edge_id : '',
          source: typeof edge.source_post_id === 'string' ? edge.source_post_id : '',
          target: typeof edge.target_post_id === 'string' ? edge.target_post_id : '',
          type: typeof edge.edge_type === 'string' && edge.edge_type.trim() ? edge.edge_type.trim() : 'edge',
          status: typeof edge.status === 'string' && edge.status ? edge.status : 'unknown',
          rationale: typeof edge.rationale === 'string' ? edge.rationale : '',
          votes: {
            up: Number(edge.votes && edge.votes.up) || 0,
            down: Number(edge.votes && edge.votes.down) || 0,
            score: Number(edge.votes && edge.votes.score) || 0,
            mine: Number(edge.votes && edge.votes.mine) || 0,
          },
          walks: {
            out: Number(edge.walks && edge.walks.out) || 0,
            in: Number(edge.walks && edge.walks.in) || 0,
            total: Number(edge.walks && edge.walks.total) || 0,
          },
          createdAt: Number(edge.created_at) || 0,
        }))
        .sort((left, right) => {
          const byType = left.type.localeCompare(right.type)
          if (byType !== 0) return byType
          if (left.createdAt !== right.createdAt) return left.createdAt - right.createdAt
          return left.id.localeCompare(right.id)
        }), [edges])

      const counts = useMemo(() => {
        const map = new Map()
        for (const arrow of arrows) map.set(arrow.type, (map.get(arrow.type) || 0) + 1)
        return Array.from(map.entries()).sort((left, right) =>
          right[1] - left[1] || left[0].localeCompare(right[0]))
      }, [arrows])

      const postLabel = (postId) => {
        const post = postById.get(postId)
        return post ? docTitle(post) : shortKey(postId)
      }

      const postOptions = useMemo(() => asArray(posts)
        .filter((post) => post && typeof post.post_id === 'string' && post.visibility !== 'pruned')
        .slice()
        .sort(compareByCreation)
        .map((post) => ({ id: post.post_id, label: docTitle(post) })), [posts])
      const [sourceId, setSourceId] = useState('')
      const [targetId, setTargetId] = useState('')
      const [edgeType, setEdgeType] = useState('subtag_of')
      const [rationale, setRationale] = useState('')
      const [submitting, setSubmitting] = useState(false)
      const endsValid = sourceId !== '' && targetId !== '' && sourceId !== targetId

      async function createArrow() {
        if (pending || submitting || !endsValid) return
        setSubmitting(true)
        try {
          const created = await onCreateEdge({
            source_post_id: sourceId,
            target_post_id: targetId,
            edge_type: edgeType,
            rationale: rationale.trim(),
          })
          if (created) {
            setSourceId('')
            setTargetId('')
            setRationale('')
          }
        } finally {
          setSubmitting(false)
        }
      }

      const heading = h('div', { className: 'stet-arrowsHeading' },
        h('p', { className: 'stet-eyebrow' }, 'Associative graph'),
        h('h2', { className: 'stet-arrowsTitle' }, 'Arrows'))

      const arrowForm = h('div', { className: 'stet-arrowForm', 'data-stet-arrow-form': '' },
        h('p', { className: 'stet-arrowsFormTitle' }, 'Add an arrow'),
        postOptions.length < 2
          ? h('p', { className: 'stet-emptyText' },
            'Create another post first: an arrow needs a source and a target.')
          : h('div', { className: 'stet-arrowFields' },
            h('label', { className: 'stet-arrowField' },
              h('span', { className: 'stet-arrowFieldLabel' }, 'Source'),
              h('select', {
                className: 'stet-arrowSelect',
                'data-stet-edge-source': '',
                value: sourceId,
                onChange: (event) => setSourceId(event.target.value),
              },
                h('option', { value: '' }, 'Choose a post'),
                postOptions.map((option) => h('option', { key: option.id, value: option.id }, option.label)))),
            h('label', { className: 'stet-arrowField' },
              h('span', { className: 'stet-arrowFieldLabel' }, 'Target'),
              h('select', {
                className: 'stet-arrowSelect',
                'data-stet-edge-target': '',
                value: targetId,
                onChange: (event) => setTargetId(event.target.value),
              },
                h('option', { value: '' }, 'Choose a post'),
                postOptions.map((option) => h('option', { key: option.id, value: option.id }, option.label)))),
            h('label', { className: 'stet-arrowField' },
              h('span', { className: 'stet-arrowFieldLabel' }, 'Relation'),
              h('select', {
                className: 'stet-arrowSelect',
                'data-stet-edge-type': '',
                value: edgeType,
                onChange: (event) => setEdgeType(event.target.value),
              },
                h('option', { value: 'subtag_of' }, 'subtag_of'),
                h('option', { value: 'next' }, 'next'),
                h('option', { value: 'starts' }, 'starts'))),
            h('label', { className: 'stet-arrowField stet-arrowFieldWide' },
              h('span', { className: 'stet-arrowFieldLabel' }, 'Rationale'),
              h('input', {
                className: 'stet-arrowInput',
                'data-stet-edge-rationale': '',
                type: 'text',
                value: rationale,
                placeholder: 'Why does this arrow exist?',
                onChange: (event) => setRationale(event.target.value),
              })),
            h('div', { className: 'stet-arrowFormActions' },
              h('button', {
                type: 'button',
                className: 'stet-btn stet-btnPrimary',
                'data-stet-edge-submit': '',
                disabled: Boolean(pending) || submitting || !endsValid,
                onClick: () => { void createArrow() },
              }, submitting ? 'Adding\u2026' : 'Add arrow')),
            sourceId !== '' && targetId !== '' && sourceId === targetId
              ? h('p', { className: 'stet-arrowFieldHint', role: 'alert' }, 'Source and target must be different posts.')
              : null))

      const arrowList = arrows.length === 0
        ? h('div', { className: 'stet-arrowsEmpty' },
          h('p', { className: 'stet-emptyTitle' }, 'No arrows yet'),
          h('p', { className: 'stet-emptyText' }, 'Add the first one below.'))
        : h('div', null,
          h('p', { className: 'stet-arrowsIntro' },
            arrows.length + ' ' + (arrows.length === 1 ? 'arrow' : 'arrows') +
            ' \u00b7 ' + counts.length + ' ' + (counts.length === 1 ? 'type' : 'types')),
          h('ul', { className: 'stet-arrowSummary', 'aria-label': 'Arrow types' },
            counts.map(([type, count]) => h('li', { key: type, className: 'stet-arrowSummaryItem' },
              h('span', { className: 'stet-arrowSummaryType' }, type),
              h('span', { className: 'stet-arrowSummaryCount' }, String(count))))),
          h('ol', { className: 'stet-arrowList', 'aria-label': 'Arrows list' },
            arrows.map((arrow) => h('li', {
              key: arrow.id || arrow.source + '\u0000' + arrow.target + '\u0000' + arrow.type,
              className: 'stet-arrow',
              'data-edge-id': arrow.id,
              'data-edge-type': arrow.type,
              'data-edge-status': arrow.status,
            },
              h('div', { className: 'stet-arrowTop' },
                h('span', { className: 'stet-arrowType' }, arrow.type),
                h('span', { className: 'stet-arrowStatus' }, arrow.status)),
              h('p', { className: 'stet-arrowEnds' },
                h('button', {
                  type: 'button',
                  className: 'stet-arrowEnd stet-arrowEndButton',
                  'data-stet-edge-follow-in': arrow.id,
                  title: 'Follow this arrow backwards to its source',
                  disabled: Boolean(pending),
                  onClick: () => { void onFollowEdge(arrow.id, 'in', arrow.source) },
                }, postLabel(arrow.source)),
                h('span', { className: 'stet-arrowGlyph', 'aria-hidden': true }, ' \u2192 '),
                h('button', {
                  type: 'button',
                  className: 'stet-arrowEnd stet-arrowEndButton',
                  'data-stet-edge-follow-out': arrow.id,
                  title: 'Follow this arrow to its target',
                  disabled: Boolean(pending),
                  onClick: () => { void onFollowEdge(arrow.id, 'out', arrow.target) },
                }, postLabel(arrow.target))),
              h('div', { className: 'stet-arrowSignals' },
                h('button', {
                  type: 'button',
                  className: 'stet-btn stet-btnQuiet',
                  'data-stet-edge-upvote': arrow.id,
                  'aria-pressed': arrow.votes.mine === 1,
                  disabled: Boolean(pending),
                  onClick: () => { void onVoteEdge(arrow.id, arrow.votes.mine === 1 ? 0 : 1) },
                }, 'Upvote'),
                h('span', { className: 'stet-arrowScore', 'data-stet-edge-score': arrow.id },
                  arrow.votes.score > 0 ? '+' + arrow.votes.score : String(arrow.votes.score)),
                h('button', {
                  type: 'button',
                  className: 'stet-btn stet-btnQuiet',
                  'data-stet-edge-downvote': arrow.id,
                  'aria-pressed': arrow.votes.mine === -1,
                  disabled: Boolean(pending),
                  onClick: () => { void onVoteEdge(arrow.id, arrow.votes.mine === -1 ? 0 : -1) },
                }, 'Downvote'),
                h('span', { className: 'stet-arrowWalks', 'data-stet-edge-walks': arrow.id },
                  arrow.walks.total + ' ' + (arrow.walks.total === 1 ? 'walk' : 'walks'))),
              arrow.rationale.trim()
                ? h('p', { className: 'stet-arrowRationale' }, arrow.rationale)
                : null,
              arrow.status === 'proposed' || arrow.status === 'canon'
                ? h('div', { className: 'stet-arrowActions' },
                  arrow.status === 'proposed'
                    ? h('button', {
                      type: 'button',
                      className: 'stet-btn stet-btnQuiet',
                      'data-stet-edge-canonize': arrow.id,
                      disabled: Boolean(pending),
                      onClick: () => { void onSetEdgeStatus(arrow.id, 'canon') },
                    }, 'Canonize')
                    : null,
                  h('button', {
                    type: 'button',
                    className: 'stet-btn stet-btnQuiet',
                    'data-stet-edge-prune': arrow.id,
                    disabled: Boolean(pending),
                    onClick: () => { void onSetEdgeStatus(arrow.id, 'pruned') },
                  }, 'Prune'))
                : null))))

      return h('section', {
        className: 'stet-arrowsLens',
        'data-stet-arrows-lens': '',
        'aria-label': 'Arrows',
      },
        heading,
        arrowList,
        arrowForm)
    }

    /**
     * Follow canonical `starts` and `next` arrows into ordered thread chains.
     * Edges cannot be trusted to be well formed: stop on a repeated post and mark it invalid.
     */
    function buildThreadChains(posts, edges) {
      const byId = new Map()
      for (const post of asArray(posts)) {
        if (post && typeof post.post_id === 'string') byId.set(post.post_id, post)
      }
      const nextBySource = new Map()
      for (const edge of asArray(edges)) {
        if (!edge || edge.status !== 'canon' || edge.edge_type !== 'next') continue
        if (typeof edge.source_post_id !== 'string' || typeof edge.target_post_id !== 'string') continue
        if (!nextBySource.has(edge.source_post_id)) nextBySource.set(edge.source_post_id, edge.target_post_id)
      }
      const chains = []
      for (const edge of asArray(edges)) {
        if (!edge || edge.status !== 'canon' || edge.edge_type !== 'starts') continue
        if (typeof edge.source_post_id !== 'string' || typeof edge.target_post_id !== 'string') continue
        const ids = []
        const seen = new Set()
        let cursor = edge.target_post_id
        let valid = true
        while (cursor && !seen.has(cursor)) {
          seen.add(cursor)
          ids.push(cursor)
          const next = nextBySource.get(cursor)
          if (!next) break
          if (seen.has(next)) {
            valid = false
            break
          }
          cursor = next
        }
        chains.push({
          key: edge.edge_id,
          head: edge.source_post_id,
          ids: ids,
          valid: valid,
          createdAt: Number(edge.created_at) || 0,
        })
      }
      chains.sort((left, right) => left.createdAt - right.createdAt ||
        left.key.localeCompare(right.key))
      return chains
    }

    function ThreadChain({ chain, postById, postOptions, onCreateEdge, pending }) {
      const [nextId, setNextId] = useState('')
      const chainIds = chain.ids
      const lastId = chainIds.length > 0 ? chainIds[chainIds.length - 1] : ''
      const labelFor = (postId) => {
        const post = postById.get(postId)
        return post ? docTitle(post) : shortKey(postId)
      }
      const headPost = postById.get(chain.head)
      const canAppend = lastId !== '' && nextId !== '' && nextId !== lastId

      async function append() {
        if (pending || !canAppend) return
        const created = await onCreateEdge({
          source_post_id: lastId,
          target_post_id: nextId,
          edge_type: 'next',
          rationale: 'thread continuation',
        })
        if (created) setNextId('')
      }

      return h('article', {
        className: 'stet-threadChain',
        'data-stet-thread-head': chain.head,
        'data-stet-thread-chain': chainIds.join(' '),
      },
        h('div', { className: 'stet-threadChainHead' },
          h('h3', { className: 'stet-threadChainTitle' }, headPost ? docTitle(headPost) : shortKey(chain.head)),
          h('span', { className: 'stet-threadChainCount' },
            chainIds.length + ' ' + (chainIds.length === 1 ? 'post' : 'posts') +
            (chain.valid ? '' : ' \u00b7 cycle break'))),
        chainIds.length > 0
          ? h('ol', { className: 'stet-threadChainList' },
            chainIds.map((postId, index) => h('li', {
              key: postId + ':' + index,
              className: 'stet-threadChainItem',
              'data-stet-thread-post': postId,
            },
              h('span', { className: 'stet-threadChainIndex' }, String(index + 1)),
              h('span', { className: 'stet-threadChainLabel' }, labelFor(postId)))))
          : h('p', { className: 'stet-emptyText' }, 'This thread has no canonical starts target.'),
        h('div', { className: 'stet-threadAppend' },
          h('label', { className: 'stet-arrowField' },
            h('span', { className: 'stet-arrowFieldLabel' }, 'Append after the last post'),
            h('select', {
              className: 'stet-arrowSelect',
              'data-stet-thread-next': chain.head,
              value: nextId,
              disabled: Boolean(pending) || lastId === '',
              onChange: (event) => setNextId(event.target.value),
            },
              h('option', { value: '' }, 'Choose a post'),
              postOptions.map((option) => h('option', { key: option.id, value: option.id }, option.label)))),
          h('button', {
            type: 'button',
            className: 'stet-btn stet-btnQuiet',
            'data-stet-thread-append': chain.head,
            disabled: Boolean(pending) || !canAppend,
            onClick: () => { void append() },
          }, 'Add next')))
    }

    function ThreadsLens({ posts, edges, onCreateEdge, pending }) {
      const byId = useMemo(() => {
        const map = new Map()
        for (const post of asArray(posts)) {
          if (post && typeof post.post_id === 'string') map.set(post.post_id, post)
        }
        return map
      }, [posts])
      const chains = useMemo(() => buildThreadChains(posts, edges), [posts, edges])
      const postOptions = useMemo(() => asArray(posts)
        .filter((post) => post && typeof post.post_id === 'string' && post.visibility !== 'pruned')
        .slice()
        .sort(compareByCreation)
        .map((post) => ({ id: post.post_id, label: docTitle(post) })), [posts])
      const [headId, setHeadId] = useState('')
      const [firstId, setFirstId] = useState('')
      const startValid = headId !== '' && firstId !== '' && headId !== firstId

      async function startThread() {
        if (pending || !startValid) return
        const created = await onCreateEdge({
          source_post_id: headId,
          target_post_id: firstId,
          edge_type: 'starts',
          rationale: 'thread start',
        })
        if (created) {
          setHeadId('')
          setFirstId('')
        }
      }

      return h('section', {
        className: 'stet-threadsLens',
        'data-stet-threads-lens': '',
        'aria-label': 'Threads',
      },
        h('div', { className: 'stet-arrowsHeading' },
          h('p', { className: 'stet-eyebrow' }, 'Reading order'),
          h('h2', { className: 'stet-arrowsTitle' }, 'Threads')),
        chains.length > 0
          ? h('div', { className: 'stet-threadChains' },
            chains.map((chain) => h(ThreadChain, {
              key: chain.key,
              chain: chain,
              postById: byId,
              postOptions: postOptions,
              onCreateEdge: onCreateEdge,
              pending: pending,
            })))
          : h('div', { className: 'stet-arrowsEmpty' },
            h('p', { className: 'stet-emptyTitle' }, 'No threads yet'),
            h('p', { className: 'stet-emptyText' },
              'A thread is a post with a starts arrow to its first post; next arrows continue the chain.')),
        h('div', { className: 'stet-arrowForm', 'data-stet-thread-start-form': '' },
          h('p', { className: 'stet-arrowsFormTitle' }, 'Start a thread'),
          postOptions.length < 2
            ? h('p', { className: 'stet-emptyText' },
              'Create another post first: a thread needs a head post and a first post.')
            : h('div', { className: 'stet-arrowFields' },
              h('label', { className: 'stet-arrowField' },
                h('span', { className: 'stet-arrowFieldLabel' }, 'Thread post'),
                h('select', {
                  className: 'stet-arrowSelect',
                  'data-stet-thread-head': '',
                  value: headId,
                  onChange: (event) => setHeadId(event.target.value),
                },
                  h('option', { value: '' }, 'Choose a post'),
                  postOptions.map((option) => h('option', { key: option.id, value: option.id }, option.label)))),
              h('label', { className: 'stet-arrowField' },
                h('span', { className: 'stet-arrowFieldLabel' }, 'First post'),
                h('select', {
                  className: 'stet-arrowSelect',
                  'data-stet-thread-first': '',
                  value: firstId,
                  onChange: (event) => setFirstId(event.target.value),
                },
                  h('option', { value: '' }, 'Choose a post'),
                  postOptions.map((option) => h('option', { key: option.id, value: option.id }, option.label)))),
              h('div', { className: 'stet-arrowFormActions' },
                h('button', {
                  type: 'button',
                  className: 'stet-btn stet-btnPrimary',
                  'data-stet-thread-start': '',
                  disabled: Boolean(pending) || !startValid,
                  onClick: () => { void startThread() },
                }, 'Start thread')))))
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
      const [view, setView] = useState('thread')
      const [composerTarget, setComposerTarget] = useState(undefined)
      const [docTabs, setDocTabs] = useState([])
      const [editTarget, setEditTarget] = useState(null)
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
        setEditTarget(null)
        setFocusNonce((value) => value + 1)
        setActionError(null)
      }, [])

      // Document tabs. The base tx id is captured once when the tab is first opened and is only
      // replaced after a successful save; state refreshes never move it under the author.
      const openDoc = (postId) => {
        const post = state && state.posts ? state.posts.find((item) => item.post_id === postId) : null
        if (!post || post.visibility === 'pruned') return
        setDocTabs((previous) => previous.some((tab) => tab.postId === postId)
          ? previous
          : previous.concat([{ postId: postId, baseTxId: post.tx_id === undefined ? null : post.tx_id }]))
        setEditTarget(postId)
        setComposerTarget(undefined)
        setFocusNonce((value) => value + 1)
        setActionError(null)
      }

      const activateDoc = (postId) => {
        if (!docTabs.some((tab) => tab.postId === postId)) return
        setEditTarget(postId)
        setComposerTarget(undefined)
        setFocusNonce((value) => value + 1)
        setActionError(null)
      }

      const closeDocTab = (postId) => {
        setDocTabs((previous) => previous.filter((tab) => tab.postId !== postId))
        setEditTarget((current) => (current === postId ? null : current))
        setDrafts((previous) => {
          const key = EDIT_KEY_PREFIX + postId
          if (!(key in previous)) return previous
          const next = { ...previous }
          delete next[key]
          return next
        })
      }

      const leaveEdit = () => setEditTarget(null)

      const finishSaving = useCallback(async (postId, txId) => {
        if (typeof txId === 'number' || typeof txId === 'string') {
          setDocTabs((previous) => previous.map((tab) => tab.postId === postId ? { ...tab, baseTxId: txId } : tab))
        }
        await loadState(true)
      }, [loadState])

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

      const createEdge = useCallback(async (params) => {
        if (pending) return false
        setPending({ kind: 'edge' })
        setActionError(null)
        setNotice(null)
        try {
          const created = await callHost('createEdge', params)
          await loadState(true)
          setNotice('Arrow created.')
          return created
        } catch (err) {
          setActionError('Could not create this arrow: ' + errorMessage(err))
          return false
        } finally {
          setPending(null)
        }
      }, [pending, loadState])

      const setEdgeStatus = useCallback(async (edgeId, status) => {
        if (pending) return false
        setPending({ kind: 'edge-status', edgeId: edgeId })
        setActionError(null)
        setNotice(null)
        try {
          await callHost('setEdgeStatus', { edge_id: edgeId, status: status })
          await loadState(true)
          setNotice(status === 'canon' ? 'Arrow canonized.' : 'Arrow pruned.')
          return true
        } catch (err) {
          setActionError('Could not change this arrow: ' + errorMessage(err))
          return false
        } finally {
          setPending(null)
        }
      }, [pending, loadState])

      const voteEdge = useCallback(async (edgeId, value) => {
        if (pending) return false
        setPending({ kind: 'edge-vote', edgeId: edgeId })
        setActionError(null)
        setNotice(null)
        try {
          await callHost('voteEdge', { edge_id: edgeId, value: value })
          await loadState(true)
          return true
        } catch (err) {
          setActionError('Could not vote on this arrow: ' + errorMessage(err))
          return false
        } finally {
          setPending(null)
        }
      }, [pending, loadState])

      const followEdge = useCallback(async (edgeId, direction, postId) => {
        if (pending) return false
        setPending({ kind: 'edge-walk', edgeId: edgeId })
        setActionError(null)
        setNotice(null)
        try {
          await callHost('recordEdgeWalk', { edge_id: edgeId, direction: direction })
          setView('thread')
          if (postId) setRevealId(postId)
          await loadState(true)
          return true
        } catch (err) {
          setActionError('Could not follow this arrow: ' + errorMessage(err))
          return false
        } finally {
          setPending(null)
        }
      }, [pending, loadState])

      const acceptCard = useCallback(async (cardId, text) => {
        if (pending) return false
        setPending({ kind: 'card-accept', cardId: cardId })
        setActionError(null)
        setNotice(null)
        try {
          const params = text === undefined ? { card_id: cardId } : { card_id: cardId, text: text }
          const result = await callHost('acceptMarginCard', params)
          await loadState(true)
          setNotice(result && result.status === 'modified' ? 'Margin card modified.' : 'Margin card accepted.')
          return true
        } catch (err) {
          setActionError('Could not apply this margin card: ' + errorMessage(err))
          return false
        } finally {
          setPending(null)
        }
      }, [pending, loadState])

      const dismissCard = useCallback(async (cardId) => {
        if (pending) return false
        setPending({ kind: 'card-dismiss', cardId: cardId })
        setActionError(null)
        setNotice(null)
        try {
          await callHost('dismissMarginCard', { card_id: cardId })
          await loadState(true)
          setNotice('Margin card dismissed.')
          return true
        } catch (err) {
          setActionError('Could not dismiss this margin card: ' + errorMessage(err))
          return false
        } finally {
          setPending(null)
        }
      }, [pending, loadState])

      const reanalyzeVoice = useCallback(async () => {
        if (pending) return false
        setPending({ kind: 'taste' })
        setActionError(null)
        setNotice(null)
        try {
          const result = await callHost('reanalyzeTaste', { manual: true })
          const count = result && Array.isArray(result.snapshots) ? result.snapshots.length : 0
          await loadState(true)
          setNotice(count > 0
            ? 'Voice rechecked across ' + count + (count === 1 ? ' scope.' : ' scopes.')
            : 'Voice profile is current.')
          return true
        } catch (err) {
          setActionError('Could not reanalyze your voice: ' + errorMessage(err))
          return false
        } finally {
          setPending(null)
        }
      }, [pending, loadState])

      const setActiveProfile = useCallback(async (profile) => {
        if (pending) return false
        setPending({ kind: 'active-profile' })
        setActionError(null)
        setNotice(null)
        try {
          const result = await callHost('setActiveProfile', { profile: profile })
          await loadState(true)
          const next = result && typeof result.active_profile === 'string'
            ? result.active_profile : profile
          setNotice('Active Mode: ' +
            (next === 'revising' ? 'Revising' : next === 'drafting' ? 'Drafting' : 'Summoned') + '.')
          return true
        } catch (err) {
          setActionError('Could not change Active Mode: ' + errorMessage(err))
          return false
        } finally {
          setPending(null)
        }
      }, [pending, loadState])

      const handlePulseIngested = useCallback(() => { void loadState(true) }, [loadState])

      const allPosts = state ? state.posts : EMPTY
      const posts = useMemo(() => threadPosts(allPosts), [allPosts])
      const edges = state ? state.edges : EMPTY
      const bursts = state ? state.bursts : EMPTY
      const cards = state ? state.cards : EMPTY
      const activeProfile = state ? state.active_profile : 'summoned'
      const forest = useMemo(() => buildForest(posts), [posts])
      const edgesByPost = useMemo(() => groupEdges(edges), [edges])
      const cardsByPost = useMemo(() => {
        const grouped = new Map()
        for (const card of cards) {
          if (!card || card.status !== 'proposed') continue
          const list = grouped.get(card.post_id)
          if (list) list.push(card)
          else grouped.set(card.post_id, [card])
        }
        return grouped
      }, [cards])
      const last = useMemo(() => lastBurst(bursts), [bursts])
      const composerKey = composerTarget === undefined ? null : composerTarget === null ? ROOT_KEY : composerTarget

      // Inject document candidates: every other non-pruned post with text, in stable creation order.
      const injectChoices = useMemo(() => {
        if (!state) return EMPTY
        return posts.slice().sort(compareByCreation)
          .filter((post) => post.visibility !== 'pruned')
          .map((post) => ({ post_id: post.post_id, title: docTitle(post), text: postMarkdown(post) }))
          .filter((choice) => choice.text.trim() !== '')
      }, [state, posts])

      const contextValue = {
        readerMode: readerMode,
        composerTarget: composerTarget,
        drafts: drafts,
        focusNonce: focusNonce,
        pending: pending,
        revealId: revealId,
        forest: forest,
        edgesByPost: edgesByPost,
        cardsByPost: cardsByPost,
        registerPostRef: registerPostRef,
        openComposer: openComposer,
        closeComposer: closeComposer,
        updateDraft: updateDraft,
        finishPosting: finishPosting,
        prunePost: prunePost,
        cueTurn: cueTurn,
        acceptCard: acceptCard,
        dismissCard: dismissCard,
        onPulseIngested: handlePulseIngested,
        openDoc: openDoc,
        editTarget: editTarget,
        injectChoices: injectChoices,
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
      } else if (view === 'arrows') {
        content = h(ArrowsLens, {
          posts: allPosts,
          edges: edges,
          onCreateEdge: createEdge,
          onSetEdgeStatus: setEdgeStatus,
          onVoteEdge: voteEdge,
          onFollowEdge: followEdge,
          pending: pending,
        })
      } else if (view === 'threads') {
        content = h(ThreadsLens, {
          posts: allPosts,
          edges: edges,
          onCreateEdge: createEdge,
          pending: pending,
        })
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

      const newThreadComposer = !readerMode && view === 'thread' && composerTarget === null
        ? h(Composer, {
          composerKey: ROOT_KEY,
          parentId: null,
          docId: null,
          nodeId: null,
          anchorIds: [],
          draft: drafts[ROOT_KEY] || '',
          focusNonce: focusNonce,
          onDraftChange: (value) => updateDraft(ROOT_KEY, value),
          onCancel: () => closeComposer(ROOT_KEY),
          onPosted: (createdId, warning) => finishPosting(ROOT_KEY, createdId, warning),
          onPulseIngested: handlePulseIngested,
          docChoices: injectChoices,
        })
        : null

      // Document dock + the one edit composer (only while a tab is selected and Reader Mode is off).
      const docDock = !readerMode && view === 'thread' && docTabs.length > 0
        ? h('div', { className: 'stet-docDock', 'data-stet-doc-dock': '' },
          h('div', { className: 'stet-docDockLabel', id: 'stet-docTabs-label' }, 'Open documents'),
          h('div', { className: 'stet-docTabs', role: 'tablist', 'aria-labelledby': 'stet-docTabs-label' },
            docTabs.map((tab) => {
              const tabPost = state ? state.posts.find((post) => post.post_id === tab.postId) : null
              const title = docTitle(tabPost || { post_id: tab.postId })
              const selected = editTarget === tab.postId
              return h('div', { key: tab.postId, className: 'stet-docTabShell' + (selected ? ' stet-docTabShell--active' : ''), role: 'presentation' },
                h('button', {
                  type: 'button',
                  role: 'tab',
                  'aria-selected': selected,
                  tabIndex: selected ? 0 : -1,
                  className: 'stet-docTab' + (selected ? ' stet-docTab--active' : ''),
                  title: title,
                  onClick: () => activateDoc(tab.postId),
                }, title),
                h('button', {
                  type: 'button',
                  className: 'stet-docTabClose',
                  'aria-label': 'Close ' + title,
                  title: 'Close ' + title,
                  onClick: () => closeDocTab(tab.postId),
                }, '\u00d7'))
            })))
        : null

      const editTab = editTarget ? docTabs.find((tab) => tab.postId === editTarget) : null
      const editPost = editTab && state ? state.posts.find((post) => post.post_id === editTab.postId) : null
      const editDraftKey = editTarget ? EDIT_KEY_PREFIX + editTarget : null
      const editComposer = !readerMode && view === 'thread' && editTab && editPost && editDraftKey
        ? h(Composer, {
          key: 'edit:' + editTarget,
          mode: 'edit',
          composerKey: editDraftKey,
          postId: editTarget,
          parentId: null,
          docId: editTarget,
          baseTxId: editTab.baseTxId,
          nodeHints: postNodes(editPost).map((node) => ({
            node_id: node.node_id, kind: node.kind, attribution_json: node.attribution_json,
          })),
          anchorIds: postNodes(editPost).map((node) => node.node_id).filter((id) => typeof id === 'string'),
          draft: typeof drafts[editDraftKey] === 'string' ? drafts[editDraftKey] : postMarkdown(editPost),
          focusNonce: focusNonce,
          docChoices: injectChoices,
          onDraftChange: (value) => updateDraft(editDraftKey, value),
          onCancel: leaveEdit,
          onSaved: (postId, txId) => finishSaving(postId, txId),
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
                  disabled: pending !== null,
                  onClick: () => { void reanalyzeVoice() },
                  title: 'Run a full-corpus Author Taste Profile reanalysis',
                  'data-stet-reanalyze': '',
                }, pending && pending.kind === 'taste' ? 'Reanalyzing\u2026' : 'Reanalyze my voice'),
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
                  'aria-pressed': view === 'arrows',
                  onClick: () => setView((current) => current === 'arrows' ? 'thread' : 'arrows'),
                  title: 'Show the associative post_edges graph',
                }, view === 'arrows' ? 'Thread' : 'Arrows'),
                h('button', {
                  type: 'button',
                  className: 'stet-btn',
                  'aria-pressed': view === 'threads',
                  onClick: () => setView((current) => current === 'threads' ? 'thread' : 'threads'),
                  title: 'Follow starts/next Arrows as ordered thread chains',
                }, 'Threads'),
                h('button', {
                  type: 'button',
                  className: 'stet-btn',
                  'aria-pressed': readerMode,
                  onClick: toggleReader,
                  title: 'Hide editing controls and center a comfortable reading column',
                }, 'Reader mode'),
                readerMode || view !== 'thread'
                  ? null
                  : h('button', {
                    type: 'button',
                    className: 'stet-btn stet-btnPrimary',
                    onClick: () => { setView('thread'); openComposer(null) },
                  }, 'New thread'),
                h('label', { className: 'stet-profileControl' },
                  h('span', { className: 'stet-profileLabel' }, 'Active Mode'),
                  h('select', {
                    className: 'stet-profileSelect',
                    'aria-label': 'Active Mode profile',
                    'data-stet-active-profile': activeProfile,
                    title: 'Choose how Active Mode may propose margin cards',
                    value: activeProfile,
                    disabled: pending !== null,
                    onChange: (event) => { void setActiveProfile(event.target.value) },
                  }, ACTIVE_PROFILE_OPTIONS.map(([value, label]) =>
                    h('option', { key: value, value: value }, label)))))),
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
            docDock,
            editComposer,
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
.stet-profileControl { display: inline-flex; align-items: center; gap: 4px; color: var(--dsw-alias-label-tertiary); font-size: 11.5px; line-height: 17px; white-space: nowrap; }
.stet-profileSelect { box-sizing: border-box; height: 30px; padding: 0 6px; border: 0; border-radius: var(--dsw-radius-md, 8px); background: var(--dsw-alias-bg-base); color: var(--dsw-alias-label-primary); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); font: inherit; font-size: 12px; line-height: 18px; cursor: pointer; }
.stet-profileSelect:focus-visible { outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: 2px; }
.stet-profileSelect:disabled { opacity: .45; cursor: not-allowed; }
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
.stet-arrowsLens { margin-top: 18px; }
.stet-arrowsHeading { margin-bottom: 2px; }
.stet-arrowsTitle { margin: 0; font-size: 19px; line-height: 26px; font-weight: 600; }
.stet-arrowsIntro { margin: 6px 0 10px; color: var(--dsw-alias-label-tertiary); font-size: 12px; line-height: 18px; font-variant-numeric: tabular-nums; }
.stet-arrowsEmpty { margin-top: 14px; padding: 16px; border-radius: var(--dsw-radius-md, 8px); background: var(--dsw-alias-bg-layer-1); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l1); }
.stet-arrowSummary { display: flex; flex-wrap: wrap; gap: 6px; list-style: none; margin: 0 0 12px; padding: 0; }
.stet-arrowSummaryItem { display: inline-flex; align-items: center; gap: 5px; padding: 3px 9px; border-radius: 999px; background: var(--dsw-alias-bg-layer-1); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); color: var(--dsw-alias-label-secondary); font-size: 11.5px; line-height: 18px; }
.stet-arrowSummaryCount { color: var(--dsw-alias-label-tertiary); font-variant-numeric: tabular-nums; }
.stet-arrowList { list-style: none; margin: 0; padding: 0; }
.stet-arrow { padding: 12px 0 13px; border-top: .5px solid var(--dsw-alias-border-l1); }
.stet-arrowTop { display: flex; align-items: center; justify-content: space-between; gap: 10px; }
.stet-arrowType { color: var(--dsw-alias-label-secondary); font-family: var(--dsw-font-mono, ui-monospace, SFMono-Regular, Menlo, monospace); font-size: 11px; }
.stet-arrowStatus { color: var(--dsw-alias-label-tertiary); font-size: 11px; }
.stet-arrowEnds { margin: 6px 0 0; font-size: 14px; line-height: 20px; }
.stet-arrowGlyph { color: var(--dsw-alias-label-tertiary); }
.stet-arrowEndButton { padding: 0; border: 0; background: transparent; color: var(--dsw-alias-label-primary); font: inherit; text-align: left; cursor: pointer; text-decoration: underline dotted; text-underline-offset: 2px; }
.stet-arrowEndButton:focus-visible { outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: 2px; }
.stet-arrowEndButton:disabled { color: var(--dsw-alias-label-tertiary); cursor: default; }
.stet-arrowSignals { display: flex; align-items: center; flex-wrap: wrap; gap: 2px 7px; margin-top: 5px; color: var(--dsw-alias-label-tertiary); font-size: 11.5px; line-height: 18px; }
.stet-arrowScore { min-width: 22px; text-align: center; font-variant-numeric: tabular-nums; }
.stet-arrowWalks { margin-left: auto; color: var(--dsw-alias-label-tertiary); font-variant-numeric: tabular-nums; }
.stet-arrowRationale { margin: 5px 0 0; color: var(--dsw-alias-label-secondary); font-size: 12.5px; line-height: 19px; white-space: pre-wrap; overflow-wrap: anywhere; }
.stet-arrowActions { display: flex; justify-content: flex-end; gap: 4px; margin-top: 4px; }
.stet-arrowForm { margin-top: 22px; padding: 14px 16px 16px; border-radius: var(--dsw-radius-md, 8px); background: var(--dsw-alias-bg-layer-1); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l1); }
.stet-arrowsFormTitle { margin: 0 0 10px; font-size: 13px; line-height: 19px; font-weight: 600; }
.stet-arrowFields { display: grid; grid-template-columns: 1fr 1fr; gap: 10px 12px; }
.stet-arrowField { display: flex; flex-direction: column; gap: 4px; min-width: 0; }
.stet-arrowFieldWide { grid-column: 1 / -1; }
.stet-arrowFieldLabel { color: var(--dsw-alias-label-tertiary); font-size: 11px; line-height: 16px; }
.stet-arrowSelect, .stet-arrowInput { box-sizing: border-box; width: 100%; height: 31px; padding: 0 8px; border: 0; border-radius: var(--dsw-radius-sm, 6px); background: var(--dsw-alias-bg-base); color: var(--dsw-alias-label-primary); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); font: inherit; font-size: 12.5px; }
.stet-arrowSelect:focus-visible, .stet-arrowInput:focus-visible { outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: 1px; }
.stet-arrowFormActions { display: flex; justify-content: flex-end; grid-column: 1 / -1; }
.stet-arrowFieldHint { grid-column: 1 / -1; margin: 0; color: var(--dsw-alias-state-error-primary); font-size: 12px; line-height: 18px; }
.stet-threadsLens { margin-top: 18px; }
.stet-threadChains { display: flex; flex-direction: column; gap: 12px; margin-top: 14px; }
.stet-threadChain { padding: 14px 16px; border-radius: var(--dsw-radius-md, 8px); background: var(--dsw-alias-bg-layer-1); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l1); }
.stet-threadChainHead { display: flex; align-items: baseline; justify-content: space-between; gap: 10px; }
.stet-threadChainTitle { margin: 0; font-size: 16px; line-height: 23px; font-weight: 600; }
.stet-threadChainCount { color: var(--dsw-alias-label-tertiary); font-size: 11px; white-space: nowrap; }
.stet-threadChainList { list-style: none; margin: 10px 0 0; padding: 0; }
.stet-threadChainItem { display: flex; align-items: baseline; gap: 8px; padding: 4px 0; border-top: .5px solid var(--dsw-alias-border-l1); }
.stet-threadChainIndex { width: 20px; flex: none; color: var(--dsw-alias-label-tertiary); font-family: var(--dsw-font-mono, ui-monospace, SFMono-Regular, Menlo, monospace); font-size: 11px; }
.stet-threadChainLabel { min-width: 0; font-size: 13.5px; line-height: 20px; overflow-wrap: anywhere; }
.stet-threadAppend { display: flex; align-items: flex-end; gap: 8px; margin-top: 10px; }
.stet-threadAppend .stet-arrowField { flex: 1 1 auto; }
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
.stet-docDock { margin: 16px 0 2px; padding: 8px 10px 7px; border-radius: var(--dsw-radius-lg, 12px); background: var(--dsw-alias-bg-layer-1); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l1); }
.stet-docDockLabel { margin: 0 0 6px; color: var(--dsw-alias-label-tertiary); font-size: 10.5px; font-weight: 600; letter-spacing: .1em; line-height: 15px; text-transform: uppercase; }
.stet-docTabs { display: flex; flex-wrap: wrap; align-items: stretch; gap: 4px; }
.stet-docTabShell { display: inline-flex; align-items: center; max-width: 100%; min-width: 0; border-radius: var(--dsw-radius-md, 8px); background: transparent; box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); overflow: hidden; }
.stet-docTabShell--active { background: var(--dsw-alias-bg-base); box-shadow: inset 0 0 0 .5px var(--dsw-alias-state-business-primary); }
.stet-docTab { min-width: 0; max-width: 260px; height: 28px; padding: 0 2px 0 10px; border: 0; background: transparent; color: var(--dsw-alias-label-secondary); font: inherit; font-size: 12px; line-height: 18px; text-align: left; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; cursor: pointer; }
.stet-docTab:hover { color: var(--dsw-alias-label-primary); }
.stet-docTab--active { color: var(--dsw-alias-label-primary); font-weight: 600; }
.stet-docTab:focus-visible { outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: -2px; border-radius: var(--dsw-radius-md, 8px); }
.stet-docTabClose { display: inline-flex; align-items: center; justify-content: center; width: 24px; height: 28px; flex: none; padding: 0; border: 0; background: transparent; color: var(--dsw-alias-label-tertiary); font: inherit; font-size: 15px; line-height: 1; cursor: pointer; }
.stet-docTabClose:hover { color: var(--dsw-alias-label-primary); background: var(--dsw-alias-interactive-bg-hover); }
.stet-docTabClose:focus-visible { outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: -2px; }
.stet-composer { margin: 12px 0 6px; padding: 12px 14px; border-radius: var(--dsw-radius-lg, 12px); background: var(--dsw-alias-bg-layer-1); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l1); }
.stet-composerLabel { display: block; margin: 0 0 2px; color: var(--dsw-alias-label-primary); font-size: 13px; font-weight: 600; line-height: 20px; }
.stet-composerHint { margin: 0 0 8px; color: var(--dsw-alias-label-tertiary); font-size: 11.5px; line-height: 17px; }
.stet-cmHost { min-width: 0; }
.stet-cmHost .cm-editor { border-radius: var(--dsw-radius-md, 8px); background: var(--dsw-alias-bg-base); color: var(--dsw-alias-label-primary); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); font: inherit; font-size: 14px; line-height: 22px; }
.stet-cmHost .cm-editor.cm-focused { outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: -1px; }
.stet-cmHost .cm-scroller { padding: 8px 10px; min-height: 92px; font-family: inherit; line-height: 22px; }
.stet-cmHost .cm-content { padding: 0; min-height: 76px; caret-color: var(--dsw-alias-label-primary); }
.stet-cmHost .cm-line { padding: 0; }
.stet-cmHost .cm-placeholder { color: var(--dsw-alias-label-tertiary); }
.stet-cmHost .cm-cursor, .stet-cmHost .cm-dropCursor { border-left-color: var(--dsw-alias-label-primary); }
.stet-cmHost .cm-selectionBackground, .stet-cmHost .cm-content ::selection { background: color-mix(in srgb, var(--dsw-alias-state-business-primary) 22%, transparent); }
.stet-cmHost .cm-editor:focus-within { outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: -1px; }
.stet-cmHost .cm-tooltip { border-radius: var(--dsw-radius-md, 8px); }
.stet-composerBar { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 8px 10px; margin-top: 8px; }
.stet-pulseStat { min-width: 0; color: var(--dsw-alias-label-tertiary); font-size: 11px; line-height: 17px; font-variant-numeric: tabular-nums; overflow-wrap: anywhere; }
.stet-pulseStat[data-stet-pulse-error="true"] { color: var(--dsw-alias-state-error-primary); }
.stet-composerButtons { display: flex; align-items: center; gap: 6px; margin-left: auto; }
.stet-composerError { margin: 8px 0 0; color: var(--dsw-alias-state-error-primary); font-size: 12px; line-height: 18px; overflow-wrap: anywhere; }
.stet-injectRow { margin-top: 8px; }
.stet-injectPanel { margin-top: 6px; padding: 8px 10px; border-radius: var(--dsw-radius-md, 8px); background: var(--dsw-alias-bg-base); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); }
.stet-injectList { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 1px; max-height: 190px; overflow-y: auto; }
.stet-injectChoice { display: flex; align-items: flex-start; gap: 7px; padding: 3px 2px; color: var(--dsw-alias-label-primary); font-size: 12.5px; line-height: 18px; cursor: pointer; }
.stet-injectChoice input { margin: 2px 0 0; flex: none; accent-color: var(--dsw-alias-state-business-primary); }
.stet-injectChoiceTitle { min-width: 0; overflow-wrap: anywhere; }
.stet-injectActions { display: flex; justify-content: flex-end; gap: 6px; margin-top: 6px; }
.stet-injectEmpty { margin: 0; color: var(--dsw-alias-label-tertiary); font-size: 12px; line-height: 18px; }
.stet-marginCards { margin: 10px 0 2px; }
.stet-marginCardsTitle { margin: 0 0 5px; color: var(--dsw-alias-label-tertiary); font-size: 10.5px; font-weight: 600; letter-spacing: .1em; line-height: 15px; text-transform: uppercase; }
.stet-cardList { list-style: none; display: flex; flex-direction: column; gap: 6px; margin: 0; padding: 0; }
.stet-card { padding: 8px 10px; border-radius: var(--dsw-radius-md, 8px); background: var(--dsw-alias-bg-layer-1); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l1); }
.stet-cardHead { display: flex; align-items: baseline; gap: 7px; margin-bottom: 3px; }
.stet-cardRecipe { color: var(--dsw-alias-label-primary); font-size: 11px; font-weight: 600; line-height: 17px; letter-spacing: .04em; text-transform: uppercase; }
.stet-cardKind { color: var(--dsw-alias-label-tertiary); font-size: 11px; line-height: 17px; }
.stet-cardBody { margin: 0; color: var(--dsw-alias-label-primary); font-size: 13px; line-height: 20px; overflow-wrap: anywhere; }
.stet-cardRationale { margin: 2px 0 0; color: var(--dsw-alias-label-secondary); font-size: 12px; line-height: 18px; overflow-wrap: anywhere; }
.stet-cardDiff { margin-top: 5px; color: var(--dsw-alias-label-tertiary); font-size: 12px; line-height: 18px; overflow-wrap: anywhere; }
.stet-cardDiffLabel { font-weight: 600; }
.stet-cardDiff q { color: var(--dsw-alias-label-secondary); quotes: none; }
.stet-cardDiffArrow { color: var(--dsw-alias-state-business-primary); }
.stet-cardActions { display: flex; align-items: center; flex-wrap: wrap; gap: 2px; margin: 5px 0 0 -8px; }
.stet-cardModify { margin-top: 7px; }
.stet-cardModifyLabel { display: block; margin: 0 0 4px; color: var(--dsw-alias-label-secondary); font-size: 12px; line-height: 18px; }
.stet-cardTextarea { box-sizing: border-box; width: 100%; min-height: 70px; padding: 6px 8px; border: 0; border-radius: var(--dsw-radius-md, 8px); background: var(--dsw-alias-bg-base); color: var(--dsw-alias-label-primary); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); font: inherit; font-size: 13px; line-height: 20px; resize: vertical; }
.stet-cardTextarea:focus { outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: -1px; }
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

    /**
     * The one Stet panel. In v8 mode it is the v8 Field (the single live vault, `/api/stet-v8`);
     * otherwise the legacy v7 thread page. Until the mode is decided it renders a neutral shell
     * with the same `data-stet-page` marker, so a legacy page never requests `/api/stet` against
     * a v8 file and the v8 Field never waits on a route the Host did not register.
     */
    function StetRoot() {
      const [mode, setMode] = useState(headMode.mode)
      useEffect(() => {
        const unsubscribe = headMode.subscribe(setMode)
        // Probe once, on first mount; a Config that already decided makes this a no-op.
        void headMode.decide(typeof fetch === 'function' ? fetch : undefined)
        return unsubscribe
      }, [])
      if (mode === HEAD_MODE_V8) return h(V8FieldPage)
      if (mode === HEAD_MODE_V7) return h(StetPage)
      return h('section', {
        className: 'stet-page',
        'data-stet-page': '',
        'data-stet-head': 'unknown',
        'aria-label': 'Stet',
      },
      h('style', null, CSS),
      h('div', { className: 'stet-shell' },
        h('div', { className: 'stet-empty', 'data-stet-loading': '' },
          h('p', { className: 'stet-emptyTitle' }, 'Loading Stet\u2026'),
          h('p', { className: 'stet-emptyText' }, 'Checking which vault head this DSH host serves.'))))
    }

    const plugin = {
      inject: ['slots'],
      apply(ctx, config) {
        // The synced Config, when DSH delivers it, decides the head without any network.
        headMode.configure(config)
        if (typeof document !== 'undefined' && document.body) {
          const cjkDom = installCjkDomObserver({ root: document.body })
          if (typeof ctx?.effect === 'function') {
            ctx.effect(() => () => cjkDom.dispose(), 'stet: cjk dom observer')
          }
        }
        ctx.slots.inject('main', () => ctx.slots.register({
          name: 'main',
          key: PANEL_ID,
        }, StetRoot))
        ctx.slots.inject('sidebar.panellist', () => ctx.slots.register({
          name: 'sidebar.panellist',
          id: PANEL_ID,
          order: 60,
          label: 'Stet',
        }, StetNavIcon))
        registerEssayMode(ctx, config)
      },
    }

    /**
     * Register Draft tab inside DSH's native per-session `sidebarRight` right panel, or fall back
     * to the legacy `[data-stet-workbench-host]` portal / v7 composer takeover when `sidebarRight`
     * is absent (e.g. headless legacy tests or v7 mode).
     */
    function registerEssayMode(ctx, config) {
      const has = (name) => ctx && typeof ctx.get === 'function' && ctx.get(name) !== undefined && ctx.get(name) !== null
      const uiSession = has('uiSession') ? ctx.get('uiSession') : ctx.uiSession
      const sessions = has('sessions') ? ctx.get('sessions') : ctx.sessions
      const slots = has('slots') ? ctx.get('slots') : ctx.slots
      const layout = has('layout') ? ctx.get('layout') : ctx.layout
      const sidebarRight = has('sidebarRight') ? ctx.get('sidebarRight') : ctx.sidebarRight
      const sidebarRightTabs = has('sidebarRightTabs') ? ctx.get('sidebarRightTabs') : ctx.sidebarRightTabs
      if (!slots || typeof slots.inject !== 'function') return null

      const explicitV8 = Boolean(config && config.v8Field === true)
      const explicitV7 = Boolean(config && config.v8Field === false)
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
        const srLayout = (srCtx && typeof srCtx.get === 'function' ? srCtx.get('layout') : srCtx?.layout) || layout
        const srSlots = (srCtx && typeof srCtx.get === 'function' ? srCtx.get('slots') : srCtx?.slots) || slots

        const registerDraftType = () => srTabs.register({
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
        })
        if (typeof srCtx?.effect === 'function') {
          srCtx.effect(registerDraftType, 'stet: sidebarRight draft tab type')
        } else if (typeof ctx.effect === 'function') {
          ctx.effect(registerDraftType, 'stet: sidebarRight draft tab type')
        } else {
          registerDraftType()
        }

        if (typeof sr.registerCloseHandler === 'function') {
          const registerClose = () => sr.registerCloseHandler(STET_DRAFT_TAB_KIND, (sessionId, tab) => {
            v8Palette.handleDraftTabClosed({ sessionId, tab, sidebarRight: sr })
          })
          if (typeof srCtx?.effect === 'function') {
            srCtx.effect(registerClose, 'stet: sidebarRight draft close handler')
          } else if (typeof ctx.effect === 'function') {
            ctx.effect(registerClose, 'stet: sidebarRight draft close handler')
          } else {
            registerClose()
          }
        }

        srSlots.inject('sidebar.right.pane.tab', () => srSlots.register({
          name: 'sidebar.right.pane.tab',
          key: STET_DRAFT_TAB_ID,
        }, v8Palette.DraftTabBody))

        srSlots.inject('sidebar.right.pane.tab.title', () => srSlots.register({
          name: 'sidebar.right.pane.tab.title',
          key: STET_DRAFT_TAB_ID,
        }, v8Palette.DraftTabTitle))

        const DraftCoordinator = v8Palette.createDraftSessionCoordinator({
          sidebarRight: sr,
          headMode,
        })
        srSlots.inject('conversation.session.header.actions', () => srSlots.register({
          name: 'conversation.session.header.actions',
          id: 'stet-draft-coordinator',
        }, DraftCoordinator))

        openDraftFromConsole = (docId) => {
          if (typeof docId !== 'string' || !docId) return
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
        return true
      }

      if (!explicitV7 && sidebarRight && sidebarRightTabs && typeof sidebarRightTabs.register === 'function') {
        mountNativeSidebarRight(ctx, sidebarRight, sidebarRightTabs)
        return { mode: 'sidebar-right' }
      }

      if (!explicitV7 && typeof ctx.inject === 'function') {
        ctx.inject(['sidebarRight', 'sidebarRightTabs'], (srCtx) => {
          const sr = typeof srCtx.get === 'function' ? srCtx.get('sidebarRight') : srCtx.sidebarRight
          const srTabs = typeof srCtx.get === 'function' ? srCtx.get('sidebarRightTabs') : srCtx.sidebarRightTabs
          mountNativeSidebarRight(srCtx, sr, srTabs)
        })
      }

      if (explicitV8 && !nativeRegistered) {
        legacyDisposers.push(slots.inject('conversation.chat.aside', () => slots.register({
          name: 'conversation.chat.aside',
          priority: 95,
        }, v8Palette.WorkbenchPortalAnchor)))
        legacyDisposers.push(slots.inject('conversation.input.overlay', () => slots.register({
          name: 'conversation.input.overlay',
          id: 'stet-v8-workbench-overlay',
          order: 3,
        }, v8Palette.WorkbenchPortalAnchor)))
      }

      // Without `uiSession`, v7 Essay takeover cannot elect; in explicit v8 mode we still mount the
      // `conversation.input.left` fallback unless native `sidebarRight` already owns the workbench.
      if (!uiSession || typeof uiSession.registerPendingInteraction !== 'function') {
        if (explicitV8 && !nativeRegistered) {
          const V8OnlyLeft = v8Palette.createInputLeftSlot({ headMode, LegacyEssayButton: null })
          legacyDisposers.push(slots.inject('conversation.input.left', () => slots.register({
            name: 'conversation.input.left',
            id: 'stet-essay',
            order: 90,
          }, V8OnlyLeft)))
        } else if (!nativeRegistered && typeof ctx.inject === 'function') {
          ctx.inject(['uiSession'], (sessionCtx) => {
            if (!nativeRegistered) registerEssayMode(sessionCtx, config)
          })
        }
        return null
      }

      const publish = uiSession.registerPendingInteraction(() => ESSAY_PENDING_PRECEDENCE)
      const controller = createEssayController({ publish })
      const ui = createEssayUi(React, {
        callHost: callHost,
        Composer: Composer,
        postNodes: postNodes,
        postMarkdown: postMarkdown,
        normalizeState: normalizeState,
        controller: controller,
        sessions: sessions,
      })

      const InputLeftSlot = v8Palette.createInputLeftSlot({
        headMode,
        LegacyEssayButton: ui.EssayButton,
      })

      if (!nativeRegistered) {
        legacyDisposers.push(slots.inject('conversation.input.left', () => slots.register({
          name: 'conversation.input.left',
          id: 'stet-essay',
          order: 90,
        }, InputLeftSlot)))
      }

      if (!explicitV8 && !nativeRegistered) {
        legacyDisposers.push(slots.inject('conversation.composer', () => slots.register({
          name: 'conversation.composer',
          priority: ESSAY_CHAIN_PRIORITY,
          select: selectEssayComposer,
        }, ui.EssayPanel)))
      }

      if (typeof ctx.effect === 'function') {
        ctx.effect(() => () => controller.dispose(), 'stet: essay mode')
      }
      return { controller, ui }
    }

    if (typeof window !== 'undefined' && window.__DSH_STET_TEST__ === true) {
      plugin.__test = {
        Markdown: Markdown,
        parseMarkdown: parseMarkdown,
        buildForest: buildForest,
        groupEdges: groupEdges,
        collectFlairs: collectFlairs,
        normalizeState: normalizeState,
        isDshBoardPost: isDshBoardPost,
        threadPosts: threadPosts,
        firstNodeId: firstNodeId,
        postMarkdown: postMarkdown,
        lastBurst: lastBurst,
        safeHref: safeHref,
        callHost: callHost,
        getActiveComposer: composerBridge.getActive,
        createPulseBridge: composerBridge.bridge,
        registerEssayMode: registerEssayMode,
        selectEssayComposer: selectEssayComposer,
        StetRoot: StetRoot,
        StetPage: StetPage,
        V8FieldPage: V8FieldPage,
        EssayWorkbench: v8Palette.EssayWorkbench,
        paletteStore: v8Palette.paletteStore,
        headMode: headMode,
      }
    }
  return plugin
}
