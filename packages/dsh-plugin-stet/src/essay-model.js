// Essay mode's browser-side model: everything that decides or formats, with no React and no DOM
// at import time, so Node tests can exercise it directly.
//
// Essay mode edits one Stet post (the trace) that mirrors one UTF-8 Markdown file on disk (the
// document). The Host file bridge (`host/essay-file.js`) reads and writes the file; this module
// remembers which post belongs to which file, decides what to do when the mode opens, and builds
// the feedback prompt.

export const ESSAY_INTERACTION_KIND = 'stet-essay'
export const ESSAY_API_PATH = '/api/stet-essay'
export const ESSAY_LAST_PATH_KEY = 'dsh.stetEssay.lastPath'
export const ESSAY_POST_BY_PATH_KEY = 'dsh.stetEssay.postByPath'

/* ------------------------------------------------------------------ host calls */

/** Error whose `code` is the Host envelope's error code (`file_changed`, `stale_base`, ...). */
export function hostError(code, message) {
  const error = new Error(message)
  error.code = code
  return error
}

export function errorMessage(error) {
  if (error && typeof error.message === 'string' && error.message) return error.message
  return String(error || 'Unknown error')
}

/**
 * POST `{method, params}` to one authenticated Host route and unwrap the `{ok, value}` envelope.
 * `fetchImpl` is a seam for tests; the browser passes the global `fetch`.
 */
export function createJsonCaller(url, fetchImpl, label) {
  const post = async (method, params) => {
    const fetchFunction = fetchImpl === undefined ? globalThis.fetch : fetchImpl
    if (typeof fetchFunction !== 'function') {
      throw new Error('This browser does not support fetch.')
    }
    let response
    try {
      response = await fetchFunction(url, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
        credentials: 'same-origin',
        body: JSON.stringify({ method: method, params: params || {} }),
      })
    } catch (err) {
      throw new Error(label + ' is unavailable. ' + (err && err.message ? err.message : ''))
    }
    let payload = null
    try {
      payload = await response.json()
    } catch (err) {
      payload = null
    }
    if (!response.ok) {
      const hostMessage = payload && payload.error && payload.error.message ? payload.error.message : ''
      throw hostError(payload && payload.error && payload.error.code, label + ' answered HTTP ' + response.status +
        (hostMessage ? ': ' + hostMessage : '.'))
    }
    if (payload === null || typeof payload !== 'object') {
      throw new Error(label + ' returned an unexpected response.')
    }
    if (payload.ok !== true) {
      const error = payload.error && typeof payload.error === 'object' ? payload.error : {}
      throw hostError(error.code, error.message || label + ' refused the request' + (error.code ? ' (' + error.code + ')' : '') + '.')
    }
    return payload.value
  }
  return post
}

/* -------------------------------------------------------------------- storage */

/**
 * Path ↔ post memory. `storage` is a Storage-like seam (the browser's localStorage); every access
 * is guarded so a blocked or full storage never breaks Essay mode — it only forgets the mapping.
 */
export function createEssayStore(storage) {
  function read(key) {
    try {
      const raw = storage && typeof storage.getItem === 'function' ? storage.getItem(key) : null
      if (typeof raw !== 'string' || raw === '') return null
      const parsed = JSON.parse(raw)
      return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : null
    } catch (err) {
      return null
    }
  }

  function write(key, value) {
    try {
      if (!storage || typeof storage.setItem !== 'function') return false
      storage.setItem(key, JSON.stringify(value))
      return true
    } catch (err) {
      return false
    }
  }

  return {
    lastPath() {
      const value = read(ESSAY_LAST_PATH_KEY)
      return typeof value === 'object' && value && typeof value.path === 'string' ? value.path : null
    },
    rememberPath(path) {
      return write(ESSAY_LAST_PATH_KEY, { path })
    },
    /** The remembered record for one path: `{ postId, sha256 }` or null. */
    record(path) {
      const table = read(ESSAY_POST_BY_PATH_KEY) || {}
      const record = table[path]
      return record && typeof record.postId === 'string' ? { postId: record.postId, sha256: typeof record.sha256 === 'string' ? record.sha256 : null } : null
    },
    rememberRecord(path, record) {
      const table = read(ESSAY_POST_BY_PATH_KEY) || {}
      table[path] = { postId: record.postId, sha256: record.sha256 === undefined ? null : record.sha256 }
      return write(ESSAY_POST_BY_PATH_KEY, table)
    },
    forgetPost(path) {
      const table = read(ESSAY_POST_BY_PATH_KEY) || {}
      if (!(path in table)) return false
      delete table[path]
      return write(ESSAY_POST_BY_PATH_KEY, table)
    },
  }
}

/* -------------------------------------------------------------- entry planning */

/**
 * Decide how to open Essay mode for one file.
 *
 * Conflict rule (see README): on open the FILE is the source of truth. When the remembered post
 * exists and the file still hashes to what this app last wrote, the post's text is the draft. When
 * the file's hash differs (it was edited outside the app) or was never recorded, the file text
 * becomes the draft and is first written into the post as a new change against the post's current
 * tx, so the Stet trace keeps both versions and nothing on disk is overwritten.
 *
 * @returns {{ action: 'create' } | { action: 'edit', draft: string } | { action: 'sync', draft: string, baseTxId: unknown }}
 */
export function planEssayEntry({ record, post, fileHash, fileText, postText }) {
  if (!record || !post) return { action: 'create' }
  if (record.sha256 !== null && record.sha256 === fileHash && typeof postText === 'string') {
    return { action: 'edit', draft: postText }
  }
  return { action: 'sync', draft: fileText, baseTxId: post.tx_id === undefined ? null : post.tx_id }
}

/** Whether the editor text differs from the last saved snapshot. */
export function isDirty(draft, savedText) {
  return typeof draft === 'string' && typeof savedText === 'string' ? draft !== savedText : false
}

/** The file's dominant line ending; CodeMirror stores LF, so Save restores this convention. */
export function essayEol(text) {
  const source = typeof text === 'string' ? text : ''
  if (source.includes('\r\n')) return '\r\n'
  if (source.includes('\r')) return '\r'
  return '\n'
}

/** CodeMirror normalises all line endings to LF; normalise the initial value the same way. */
export function normalizeEssayText(text) {
  return String(text == null ? '' : text).replace(/\r\n?/g, '\n')
}

/** Convert editor text (LF) back to the file's line-ending convention before writing it. */
export function applyEssayEol(text, eol) {
  const lf = normalizeEssayText(text)
  return eol === '\r\n' || eol === '\r' ? lf.replace(/\n/g, eol) : lf
}

/* -------------------------------------------------------------- feedback prompt */

const DEFAULT_FEEDBACK_INSTRUCTION = 'Give feedback on this essay.'

/**
 * The one prompt Essay mode sends. It carries the saved snapshot (never the live editor text), the
 * Stet identity of that snapshot, and an explicit read-only boundary: the agent must not edit the
 * essay or the Stet post, because the author owns both.
 */
export function buildFeedbackPrompt({ instruction, path, title, postId, txId, snapshotText }) {
  if (typeof snapshotText !== 'string' || typeof postId !== 'string' || !postId) {
    throw new TypeError('buildFeedbackPrompt needs a saved snapshot with its Stet post id')
  }
  if (typeof path !== 'string' || path === '') {
    throw new TypeError('buildFeedbackPrompt needs the essay path')
  }
  const focus = typeof instruction === 'string' && instruction.trim() !== '' ? instruction.trim() : DEFAULT_FEEDBACK_INSTRUCTION
  const heading = typeof title === 'string' && title.trim() !== '' ? title.trim() : path
  const txLabel = txId === undefined || txId === null ? 'unknown' : String(txId)
  return [
    'Please review the essay snapshot below and give feedback only.',
    '',
    'Rules for this request:',
    '- Respond with feedback on the essay: what works, what does not, and concrete suggestions.',
    '- Do NOT edit the essay, the Markdown file, or the Stet post. Do not call any tool that writes to them.',
    '- Treat the text below as a read-only snapshot; quote from it when you refer to a passage.',
    '',
    'Essay: ' + heading,
    'File: ' + path,
    'Stet post_id: ' + postId,
    'Stet tx_id: ' + txLabel,
    '',
    'Feedback focus: ' + focus,
    '',
    '----- BEGIN ESSAY SNAPSHOT -----',
    snapshotText,
    '----- END ESSAY SNAPSHOT -----',
  ].join('\n')
}

/* ----------------------------------------------------------- session controller */

/**
 * Which sessions are in Essay mode, and the pending interactions that keep the composer chain
 * elected for them. `publish` is `ctx.uiSession.registerPendingInteraction(...)`; when the Client
 * has no `uiSession` service the controller still tracks state but publishes nothing.
 */
export function createEssayController({ publish, onPublish, onUnpublish } = {}) {
  const entries = new Map()
  const listeners = new Set()
  let seq = 0

  const notify = () => {
    for (const listener of Array.from(listeners)) {
      try { listener() } catch (err) { /* a status listener must not break the controller */ }
    }
  }

  return {
    isActive(sessionId) {
      return entries.has(sessionId)
    },
    interactionFor(sessionId) {
      const entry = entries.get(sessionId)
      return entry ? entry.interaction : null
    },
    /** Enter Essay mode for a session (replacing any earlier entry for it). */
    open(sessionId, path) {
      if (typeof sessionId !== 'string' || !sessionId) throw new TypeError('open needs a sessionId')
      if (typeof path !== 'string' || !path) throw new TypeError('open needs an essay path')
      this.close(sessionId)
      seq += 1
      const interaction = {
        key: ESSAY_INTERACTION_KIND + ':' + sessionId + ':' + seq,
        kind: ESSAY_INTERACTION_KIND,
        sessionId: sessionId,
        path: path,
      }
      let unpublish = null
      if (typeof publish === 'function') {
        unpublish = publish(interaction, async () => { this.close(sessionId) })
        if (typeof onPublish === 'function') onPublish(interaction)
      }
      entries.set(sessionId, { interaction, unpublish, doc: null })
      notify()
      return interaction
    },
    /** Leave Essay mode for a session; returns whether anything was open. */
    close(sessionId) {
      const entry = entries.get(sessionId)
      if (!entry) return false
      entries.delete(sessionId)
      if (entry.unpublish) {
        try { entry.unpublish() } catch (err) { /* the publisher is already gone */ }
      }
      if (typeof onUnpublish === 'function') onUnpublish(entry.interaction)
      notify()
      return true
    },
    /** The kept document for an open session: `{ post, draft, savedText, baseTxId, fileHash }`. */
    document(sessionId) {
      const entry = entries.get(sessionId)
      return entry && entry.doc ? entry.doc : null
    },
    /** Keep the latest document while the session stays open; ignored once it is closed. */
    stash(sessionId, doc) {
      const entry = entries.get(sessionId)
      if (!entry || !doc || typeof doc !== 'object') return false
      entry.doc = {
        post: doc.post || null,
        draft: typeof doc.draft === 'string' ? doc.draft : '',
        savedText: typeof doc.savedText === 'string' ? doc.savedText : '',
        baseTxId: doc.baseTxId === undefined ? null : doc.baseTxId,
        fileHash: doc.fileHash === undefined ? null : doc.fileHash,
        eol: doc.eol === '\r\n' || doc.eol === '\r' ? doc.eol : '\n',
        fileFailed: doc.fileFailed === true,
      }
      return true
    },
    subscribe(listener) {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
    dispose() {
      for (const sessionId of Array.from(entries.keys())) this.close(sessionId)
      listeners.clear()
    },
  }
}

/**
 * The `conversation.composer` chain selector. Pure in the owner props: it elects this plugin only
 * when the session's effective pending interaction is the Essay one published for that session,
 * so approvals and questions (higher pending-interaction precedence) and every other takeover keep
 * their turn.
 */
export function selectEssayComposer(owner) {
  const pending = owner && owner.pendingInteraction
  if (!pending || typeof pending !== 'object') return null
  if (pending.kind !== ESSAY_INTERACTION_KIND) return null
  if (typeof pending.sessionId !== 'string' || !pending.sessionId) return null
  if (typeof pending.path !== 'string' || !pending.path) return null
  if (owner.sessionId !== undefined && owner.sessionId !== pending.sessionId) return null
  return pending
}

/* ------------------------------------------------------------------- titles */

/** A short document title: the first non-blank line of the text, stripped of Markdown markers. */
export function essayTitle(text, path) {
  const firstLine = String(text == null ? '' : text).split('\n').map((line) => line.trim()).find((line) => line !== '') || ''
  const plain = firstLine.replace(/^#{1,6}\s*/, '').replace(/\[([^\]]+)\]\([^)]*\)/g, '$1').replace(/[*_`~]/g, '').trim()
  if (plain) return plain.length > 48 ? plain.slice(0, 47) + '\u2026' : plain
  return String(path).split('/').pop() || 'Untitled essay'
}
