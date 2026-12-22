// Essay mode's browser UI: the "Essay" entry button, and the composer-column takeover that edits
// one Markdown file through the existing live `Composer` (CodeMirror 6 + Automerge + pulse).
//
// Destructive boundaries this file keeps:
//   * Nothing here touches the chat draft. The takeover never calls `inputActions.send` /
//     `setDraft`; leaving the mode simply unpublishes the pending interaction so the stock composer
//     (still mounted beneath, with its draft) is elected again.
//   * `Save` is the Composer's own edit-mode save: it appends a Stet change and never clears the
//     editor. The file write happens afterwards through the Host file bridge; a conflict is shown,
//     never retried over.
//   * "Ask for feedback" sends only its own instruction field plus the SAVED snapshot, through the
//     session client, and clears only that field after success.
import {
  ESSAY_API_PATH,
  applyEssayEol,
  buildFeedbackPrompt,
  planEssayEntry,
  createEssayStore,
  createJsonCaller,
  errorMessage,
  essayEol,
  essayTitle,
  isDirty,
  normalizeEssayText,
} from './essay-model.js'

const ESSAY_CSS = `
.stet-essayButton { display: inline-flex; align-items: center; gap: 5px; height: 24px; padding: 0 8px; border: 0; border-radius: var(--dsw-radius-md, 8px); background: transparent; color: var(--dsw-alias-label-secondary); font: inherit; font-size: 12px; line-height: 18px; cursor: pointer; white-space: nowrap; }
.stet-essayButton:focus-visible { outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: 2px; }
@media (hover: hover) { .stet-essayButton:hover:not(:disabled) { background: var(--dsw-alias-interactive-bg-hover); color: var(--dsw-alias-label-primary); } }
.stet-essayButton[aria-pressed="true"] { background: var(--dsw-alias-interactive-bg-hover); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); color: var(--dsw-alias-label-primary); }
.stet-essayButton:disabled { opacity: .45; cursor: not-allowed; }
.stet-essayButtonGlyph { font-size: 13px; line-height: 1; }
.stet-essay { box-sizing: border-box; display: flex; flex-direction: column; width: 100%; min-width: 0; min-height: 0; padding: 8px calc(var(--dsh-composer-side-clearance, 0px) + 16px) 12px; color: var(--dsw-alias-label-primary); }
.stet-essayCard { box-sizing: border-box; display: flex; flex-direction: column; width: 100%; max-width: var(--dsh-chat-content-width, 780px); max-height: min(72vh, 720px); margin: 0 auto; border-radius: var(--dsw-radius-xl, 16px); background: var(--dsw-specific-input-major, var(--dsw-alias-bg-base)); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); overflow: hidden; }
.stet-essayHead { display: flex; align-items: center; gap: 8px 10px; flex-wrap: wrap; flex: none; padding: 8px 14px 0; }
.stet-essayEyebrow { color: var(--dsw-alias-label-tertiary); font-size: 10.5px; font-weight: 600; letter-spacing: .12em; line-height: 15px; text-transform: uppercase; }
.stet-essayTitle { flex: 1 1 160px; min-width: 0; margin: 0; font-size: 14px; font-weight: 600; line-height: 20px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.stet-essayPath { flex-basis: 100%; margin: 0; color: var(--dsw-alias-label-tertiary); font-family: var(--dsw-font-mono, ui-monospace, SFMono-Regular, Menlo, monospace); font-size: 11px; line-height: 16px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.stet-essayBody { display: flex; flex-direction: column; min-height: 0; overflow: hidden; flex: 1 1 auto; }
.stet-essayBody .stet-composer { display: flex; flex: 1 1 auto; flex-direction: column; min-height: 0; margin: 8px 0 0; padding: 10px 12px 10px; border-radius: 0; background: transparent; box-shadow: none; overflow: hidden; }
.stet-essayBody .stet-composerLabel { display: none; }
.stet-essayBody .stet-composerHint { margin: 0 0 6px; }
.stet-essayBody .stet-cmHost { flex: 1 1 auto; min-height: 0; display: flex; flex-direction: column; }
.stet-essayBody .stet-cmHost .cm-editor { flex: 1 1 auto; min-height: 160px; }
.stet-essayBody .stet-cmHost .cm-scroller { min-height: 0; max-height: min(52vh, 520px); overflow: auto; }
.stet-essayBody .stet-injectRow { display: none; }
.stet-essayBody .stet-composerBar { flex: none; }
.stet-essayBody .stet-composerError { flex: none; }
.stet-essayStatus { flex: none; display: flex; align-items: flex-start; justify-content: space-between; gap: 10px; margin: 0; padding: 6px 14px; border-top: .5px solid var(--dsw-alias-border-l1); color: var(--dsw-alias-label-tertiary); font-size: 12px; line-height: 18px; }
.stet-essayStatusText { min-width: 0; overflow-wrap: anywhere; }
.stet-essayStatus[data-stet-essay-state="error"] .stet-essayStatusText { color: var(--dsw-alias-state-error-primary); }
.stet-essayStatus[data-stet-essay-state="saved"] .stet-essayStatusText { color: var(--dsw-alias-label-secondary); }
.stet-essayStatusText[data-stet-essay-dirty="true"] { color: var(--dsw-alias-state-warn-primary, var(--dsw-alias-label-secondary)); }
.stet-essayFeedback { flex: none; display: flex; align-items: center; gap: 6px; padding: 0 14px 10px; }
.stet-essayFeedbackInput { box-sizing: border-box; flex: 1 1 auto; min-width: 0; height: 30px; padding: 0 10px; border: 0; border-radius: var(--dsw-radius-md, 8px); background: var(--dsw-alias-bg-base); color: var(--dsw-alias-label-primary); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2); font: inherit; font-size: 12.5px; }
.stet-essayFeedbackInput:focus-visible { outline: 2px solid var(--dsw-alias-state-business-primary); outline-offset: 1px; }
.stet-essayFeedbackInput:disabled { opacity: .55; cursor: not-allowed; }
.stet-essayLoad { display: flex; flex-direction: column; align-items: center; gap: 10px; padding: 26px 18px; text-align: center; }
.stet-essayLoadText { margin: 0; color: var(--dsw-alias-label-secondary); font-size: 13px; line-height: 20px; overflow-wrap: anywhere; }
.stet-essayLoadActions { display: flex; gap: 6px; }
.stet-essayBtns { display: inline-flex; align-items: center; gap: 6px; margin-left: auto; }
/* In the full-height composer column, let the essay card and its CodeMirror scroller use the seat. */
html[data-dsh-chat-columns-active] .stet-essay { flex: 1 1 auto; min-height: 0; }
html[data-dsh-chat-columns-active] .stet-essayCard { flex: 1 1 auto; min-height: 0; max-height: none; }
html[data-dsh-chat-columns-active] .stet-essayBody { flex: 1 1 auto; min-height: 0; }
html[data-dsh-chat-columns-active] .stet-essayBody .stet-cmHost .cm-scroller { max-height: none; }
`

/**
 * @param {typeof import('react')} React
 * @param {object} parts
 * @param {(method: string, params: object) => Promise<any>} parts.callHost `/api/stet` caller
 * @param {Function} parts.Composer the existing live composer component
 * @param {(post: object) => object[]} parts.postNodes
 * @param {(post: object) => string} parts.postMarkdown
 * @param {ReturnType<typeof import('./essay-model.js').createEssayController>} parts.controller
 * @param {Function} parts.normalizeState
 * @param {any} parts.sessions the Client `sessions` service (may be undefined)
 * Storage, fetch, prompt, confirm and prompt-path seams are optional test seams.
 */
export function createEssayUi(React, parts) {
  const h = React.createElement
  const { useState, useEffect, useRef, useCallback } = React
  const {
    callHost, Composer, postNodes, postMarkdown, controller, normalizeState,
    sessions, storage: storageSeam, fetch: fetchSeam, promptSeam,
    promptPath: promptPathSeam, confirm: confirmSeam,
  } = parts

  // Created once per plugin; no React hooks run here (this function runs inside `apply`).
  const essayCall = createJsonCaller(ESSAY_API_PATH, fetchSeam, 'The Stet essay file route')

  function browserStorage() {
    if (storageSeam !== undefined) return storageSeam
    try {
      return typeof window !== 'undefined' && window.localStorage ? window.localStorage : null
    } catch (err) {
      return null
    }
  }

  function askPath(suggested) {
    if (typeof promptPathSeam === 'function') return promptPathSeam(suggested)
    if (typeof window === 'undefined' || typeof window.prompt !== 'function') return null
    return window.prompt('Absolute path of the Markdown file to edit as an essay:', typeof suggested === 'string' ? suggested : '')
  }

  function confirmDiscard(dirty) {
    if (!dirty) return true
    if (typeof confirmSeam === 'function') return confirmSeam() === true
    if (typeof window === 'undefined' || typeof window.confirm !== 'function') return true
    return window.confirm('This essay has unsaved edits. Close Essay mode and discard them?')
  }

  const store = createEssayStore(browserStorage())

  /**
   * Resolve an essay path: the remembered one, else ask for an absolute Markdown path. `suggested`
   * pre-fills the prompt (used when the remembered file could not be opened).
   */
  function resolvePath(suggested, ask) {
    let path = typeof suggested === 'string' && suggested.trim() !== '' ? suggested.trim() : null
    if (path === null || ask === true) path = (askPath(path) || '').trim()
    if (!path) return null
    if (!path.startsWith('/') && !/^[A-Za-z]:[\\/]/.test(path)) {
      if (typeof window !== 'undefined' && typeof window.alert === 'function') {
        window.alert('Essay mode needs an absolute path to a Markdown file (ending in .md).')
      }
      return false
    }
    if (!/\.(md|markdown)$/i.test(path)) {
      if (typeof window !== 'undefined' && typeof window.alert === 'function') {
        window.alert('Essay mode edits Markdown files only: the path must end in .md or .markdown.')
      }
      return null
    }
    return path
  }

  /** Enter Essay mode for one session, reusing the last essay path without asking again. */
  function enter(sessionId) {
    const path = resolvePath(store.lastPath())
    if (!path) return false
    controller.open(sessionId, path)
    return true
  }

  /** Ask for a (different) file while Essay mode is open, then reopen on that path. */
  function chooseFile(sessionId, suggested) {
    const path = resolvePath(suggested, true)
    if (!path) return false
    controller.open(sessionId, path)
    return true
  }

  function useControllerState(sessionId) {
    const [, bump] = useState(0)
    useEffect(() => controller.subscribe(() => bump((value) => value + 1)), [controller])
    return typeof sessionId === 'string' && !!sessionId && controller.isActive(sessionId)
  }

  function EssayButton({ sessionId }) {
    // Hooks run unconditionally; a missing session simply renders nothing.
    const active = useControllerState(sessionId)
    if (typeof sessionId !== 'string' || !sessionId) return null
    return h(React.Fragment, null,
      h('style', { key: 'stet-essay-button-style' }, ESSAY_CSS),
      h('button', {
        id: 'stet-essay',
        type: 'button',
        className: 'stet-essayButton',
        title: active ? 'This session is in Essay mode' : 'Edit a Markdown essay in place (Stet records the trace)',
        'aria-pressed': active,
        disabled: active,
        'data-stet-essay-active': active ? 'true' : 'false',
        onClick: () => { void enter(sessionId) },
      },
        h('span', { className: 'stet-essayButtonGlyph', 'aria-hidden': true }, '\u270e'),
        'Essay'))
  }

  function LoadState({ message, error, onRetry, onExit, onChooseFile }) {
    return h('div', { className: 'stet-essayLoad', role: error ? 'alert' : 'status', 'data-stet-essay-loading': '' },
      h('p', { className: 'stet-essayLoadText' }, message),
      h('div', { className: 'stet-essayLoadActions' },
        error ? h('button', { type: 'button', className: 'stet-btn', onClick: onRetry }, 'Retry') : null,
        error ? h('button', { type: 'button', className: 'stet-btn', onClick: onChooseFile }, 'Choose another file\u2026') : null,
        h('button', { type: 'button', className: 'stet-btn', onClick: onExit }, 'Close essay mode')))
  }

  /** The composer takeover. `matched` is this plugin's pending interaction. */
  function EssayPanel({ matched }) {
    const sessionId = matched.sessionId
    const path = matched.path
    // A session that already had this essay open (the column was briefly taken over, or the user
    // switched sessions and came back) resumes from the kept document instead of reloading.
    const [attempt, setAttempt] = useState(0)
    const [kept] = useState(() => controller.document(sessionId))
    const [phase, setPhase] = useState(kept ? 'ready' : 'loading')
    const [loadError, setLoadError] = useState(null)
    const [loadNotice, setLoadNotice] = useState(null)
    const [post, setPost] = useState(kept ? kept.post : null)
    const [draft, setDraft] = useState(kept ? kept.draft : '')
    const [savedText, setSavedText] = useState(kept ? kept.savedText : '')
    const [baseTxId, setBaseTxId] = useState(kept ? kept.baseTxId : null)
    const [fileHash, setFileHash] = useState(kept ? kept.fileHash : null)
    const [eol, setEol] = useState(kept ? kept.eol : '\n')
    const [fileFailed, setFileFailed] = useState(kept ? kept.fileFailed === true : false)
    const [saveState, setSaveState] = useState('idle') // idle | saving | saved | error
    const [saveMessage, setSaveMessage] = useState('')
    const [instruction, setInstruction] = useState('')
    const [feedbackState, setFeedbackState] = useState('idle')
    const [feedbackMessage, setFeedbackMessage] = useState('')
    const [focusNonce, setFocusNonce] = useState(0)
    const alive = useRef(true)
    const mountedPost = useRef(null)
    // `current` mirrors the latest values synchronously: the Composer reports each keystroke
    // through onDraftChange, and a Save that follows immediately must write that text, not the
    // previous render's.
    const current = useRef({ path, post, draft, savedText, baseTxId, fileHash, eol, fileFailed })
    current.current.path = path
    current.current.post = post
    current.current.savedText = savedText
    current.current.baseTxId = baseTxId
    current.current.fileHash = fileHash
    current.current.eol = eol
    current.current.fileFailed = fileFailed
    // `draft` is written synchronously by changeDraft; fall back to the rendered value only when
    // the Composer has not reported yet.
    if (current.current.draft === undefined) current.current.draft = draft

    const changeDraft = useCallback((value) => {
      current.current.draft = value
      setDraft(value)
    }, [])

    const exit = useCallback(() => {
      const snapshot = current.current
      if (!confirmDiscard(isDirty(snapshot.draft, snapshot.savedText) || snapshot.fileFailed === true)) return
      controller.close(sessionId)
    }, [sessionId, controller])

    useEffect(() => {
      alive.current = true
      return () => {
        alive.current = false
        // Unmounting (session switch, a higher-precedence takeover such as an approval, plugin
        // reload) keeps Essay mode and its unsaved text for this session; only Close, Discard, or
        // plugin disposal leaves the mode.
        // Never stash an incomplete load: a post-less document would resume as "ready" with no
        // editor. Once there is a post the kept text, tx and hash are meaningful and resumable.
        if (current.current.post) controller.stash(sessionId, current.current)
      }
    }, [sessionId, controller])

    // Opening: read the file, load Stet state, create or sync the post exactly once, then edit.
    useEffect(() => {
      let cancelled = false
      if (controller.document(sessionId)) return
      setPhase('loading')
      setLoadError(null)
      setLoadNotice(null)
      setSaveState('idle')
      setSaveMessage('')
      setFileFailed(false)
      current.current.fileFailed = false

      const run = async () => {
        const file = await essayCall('read', { path })
        if (cancelled) return
        const rawText = typeof file.text === 'string' ? file.text : ''
        const fileText = normalizeEssayText(rawText)
        const fileEol = essayEol(rawText)
        current.current.eol = fileEol
        if (!cancelled) setEol(fileEol)
        const state = normalizeState(await callHost('state', {}))
        const record = store.record(path)
        let target = record ? state.posts.find((row) => row.post_id === record.postId) || null : null
        const plan = planEssayEntry({ record, post: target, fileHash: file.sha256, fileText, postText: target ? postMarkdown(target) : undefined })

        if (plan.action === 'create') {
          const created = await callHost('createPost', { parent_post_id: null, text: fileText })
          const postId = created && typeof created.post_id === 'string' ? created.post_id : null
          if (!postId) throw new Error('The Stet host did not return the new post id.')
          // Record the mapping before awaiting state: if this panel unmounts in the gap, the next
          // open must reuse this post instead of creating a second one for the same file.
          store.rememberRecord(path, { postId, sha256: file.sha256 })
          const fresh = normalizeState(await callHost('state', {}))
          target = fresh.posts.find((row) => row.post_id === postId) || null
          if (!target) throw new Error('The new essay post was created but is not in the Stet state yet. Reopen Essay mode to continue.')
          store.rememberRecord(path, { postId, sha256: file.sha256 })
          store.rememberPath(path)
          if (!cancelled) {
            setPost(target)
            setBaseTxId(target.tx_id === undefined ? created.tx_id : target.tx_id)
            setDraft(fileText)
            setSavedText(fileText)
            setFileHash(file.sha256)
            setLoadNotice('Created Stet post ' + postId + ' for this file.')
          }
          return
        }

        let text = normalizeEssayText(plan.draft)
        let txId = target.tx_id === undefined ? null : target.tx_id
        if (plan.action === 'sync') {
          const updated = await callHost('updatePost', { post_id: target.post_id, base_tx_id: plan.baseTxId, text })
          txId = updated && updated.tx_id !== undefined ? updated.tx_id : txId
          // The synced post has new node ids: re-read it so the editor's anchors and hints are real.
          const fresh = normalizeState(await callHost('state', {}))
          const synced = fresh.posts.find((row) => row.post_id === target.post_id)
          if (!synced) throw new Error('The essay post was synced but is not in the Stet state yet. Reopen Essay mode to continue.')
          target = synced
          store.rememberRecord(path, { postId: target.post_id, sha256: file.sha256 })
          if (!cancelled) setLoadNotice('The file changed outside Stet since it was last opened, so its current text was loaded and recorded in the post.')
        }
        store.rememberPath(path)
        if (!cancelled) {
          setPost(target)
          setBaseTxId(txId)
          setDraft(text)
          setSavedText(text)
          setFileHash(file.sha256)
        }
      }

      run()
        .then(() => { if (!cancelled) { setPhase('ready'); setFocusNonce((value) => value + 1) } })
        .catch((error) => {
          if (cancelled) return
          setLoadError(errorMessage(error) + (error && error.code ? ' (' + error.code + ')' : ''))
          setPhase('error')
        })
      return () => { cancelled = true }
      // Re-run only for an explicit retry; `attempt` is that trigger.
    }, [attempt, path])

    // The Composer stays mounted across saves; its key changes only when the post does.
    const composerKey = post ? 'stet-essay:' + post.post_id : null

    const handleSaved = useCallback(async (postId, newTxId) => {
      const snapshot = current.current
      const text = snapshot.draft
      // The Stet change is committed: the post snapshot and base tx move on regardless of the file.
      current.current.baseTxId = newTxId
      current.current.savedText = text
      if (alive.current) {
        setBaseTxId(newTxId)
        setSavedText(text)
      }
      setSaveState('saving')
      setSaveMessage('Stet change ' + String(newTxId) + ' saved. Writing the file\u2026')
      // updatePost wrote a fresh paragraph-node projection. Refresh the kept post too: if this
      // panel unmounts (a higher-precedence takeover or a session switch) and resumes from the
      // controller stash, its anchorIds/nodeHints must name the nodes the vault now holds, not
      // the ids from before the save.
      try {
        const fresh = normalizeState(await callHost('state', {}))
        const freshPost = fresh.posts.find((row) => row.post_id === postId) || null
        if (freshPost) {
          current.current.post = freshPost
          if (alive.current) setPost(freshPost)
        }
      } catch (error) {
        // The save itself succeeded. A read error must not turn it into a failed save; the next
        // opening read will supply fresh node hints.
      }
      try {
        const written = await essayCall('write', {
          path: snapshot.path,
          text: applyEssayEol(text, snapshot.eol),
          expectedHash: snapshot.fileHash,
        })
        const nextHash = written && typeof written.sha256 === 'string' ? written.sha256 : snapshot.fileHash
        current.current.fileHash = nextHash
        current.current.fileFailed = false
        store.rememberRecord(snapshot.path, { postId, sha256: nextHash })
        if (alive.current) {
          setFileHash(nextHash)
          setFileFailed(false)
          setSaveState('saved')
          setSaveMessage('Saved \u00b7 Stet tx ' + String(newTxId) + ' \u00b7 ' + shortPath(snapshot.path) + ' written.')
        }
        controller.stash(sessionId, current.current)
      } catch (error) {
        const code = error && error.code
        current.current.fileFailed = true
        if (alive.current) {
          setFileFailed(true)
          setSaveState('error')
          if (code === 'file_changed') {
            setSaveMessage('Saved to Stet (tx ' + String(newTxId) + ') but NOT written: the file changed on disk since it was loaded. ' +
              errorMessage(error))
          } else if (code === 'file_not_found') {
            setSaveMessage('Saved to Stet (tx ' + String(newTxId) + ') but the file was not written: it no longer exists. Close Essay mode and choose the file again.')
          } else {
            setSaveMessage('Saved to Stet (tx ' + String(newTxId) + ') but the file was not written: ' + errorMessage(error) +
              ' Save again to retry the file write.')
          }
        }
        controller.stash(sessionId, current.current)
      }
    }, [controller, sessionId])

    // Feedback is allowed only against the saved snapshot, so the agent sees a real Stet tx.
    const dirty = isDirty(draft, savedText)
    const canAsk = phase === 'ready' && !dirty && !fileFailed && post !== null && saveState !== 'saving'

    const sendFeedback = async () => {
      if (!canAsk || feedbackState === 'sending') return
      const snapshot = current.current
      const binding = sessions && typeof sessions.binding === 'function' ? sessions.binding(sessionId) : undefined
      const session = binding && binding.session
      const prompt = session && typeof session.prompt === 'function' ? session.prompt.bind(session) : promptSeam
      if (typeof prompt !== 'function') {
        setFeedbackState('error')
        setFeedbackMessage('Feedback could not be sent: this DSH Client has no session prompt service. The essay and chat draft were not touched.')
        return
      }
      let text
      try {
        text = buildFeedbackPrompt({
          instruction,
          path: snapshot.path,
          title: essayTitle(snapshot.savedText, snapshot.path),
          postId: snapshot.post.post_id,
          txId: snapshot.baseTxId,
          snapshotText: snapshot.savedText,
        })
      } catch (error) {
        setFeedbackState('error')
        setFeedbackMessage(errorMessage(error))
        return
      }
      setFeedbackState('sending')
      setFeedbackMessage('Sending the feedback request\u2026')
      try {
        const result = await prompt([{ type: 'text', text }], 'queue')
        if (result && result.ok === false) {
          const detail = result.error && result.error.message ? result.error.message : 'the session refused the prompt'
          throw new Error(detail)
        }
        if (result === undefined || result === null || (result.ok !== true && !(result.value && result.value.accepted === true))) {
          throw new Error('the session did not confirm the prompt')
        }
        if (!alive.current) return
        setFeedbackState('sent')
        setFeedbackMessage('Feedback request queued on the saved snapshot (tx ' + String(snapshot.baseTxId) + '). The editor was not touched.')
        setInstruction('')
      } catch (error) {
        if (!alive.current) return
        setFeedbackState('error')
        setFeedbackMessage('Feedback request failed: ' + errorMessage(error))
      }
    }

    const title = essayTitle(savedText || draft, path)
    const needsSaveBeforeFeedback = dirty || fileFailed
    const statusText = phase !== 'ready'
      ? null
      : saveState === 'saving' ? saveMessage
        : saveState === 'error' ? saveMessage
          : dirty ? 'Unsaved edits \u2014 Save records them in Stet and writes the file.'
            : saveState === 'saved' ? saveMessage : 'Saved \u00b7 no unsaved edits.'

    return h('div', { className: 'stet-essay', 'data-stet-essay': '', 'data-stet-essay-path': path },
      h('style', { key: 'stet-essay-style' }, ESSAY_CSS),
      h('div', { className: 'stet-essayCard' },
        h('div', { className: 'stet-essayHead' },
          h('span', { className: 'stet-essayEyebrow' }, 'Essay mode'),
          h('h2', { className: 'stet-essayTitle', title: title }, title),
          h('div', { className: 'stet-essayBtns' },
            h('button', { type: 'button', className: 'stet-btn stet-btnQuiet', onClick: exit, title: 'Return to the normal composer' }, 'Close essay')),
          h('p', { className: 'stet-essayPath', title: path }, path)),
        h('div', { className: 'stet-essayBody' },
          phase === 'loading'
            ? h(LoadState, { message: 'Reading ' + shortPath(path) + ' and loading the Stet trace\u2026', onExit: exit })
            : null,
          phase === 'error'
            ? h(LoadState, {
              message: 'Essay mode could not open this file: ' + loadError,
              error: true,
              onRetry: () => setAttempt((value) => value + 1),
              onChooseFile: () => { chooseFile(sessionId, path) },
              onExit: exit,
            })
            : null,
          phase === 'ready' && post && composerKey
            ? h(Composer, {
              key: composerKey,
              composerKey: composerKey,
              mode: 'edit',
              postId: post.post_id,
              parentId: null,
              docId: post.post_id,
              baseTxId: baseTxId,
              nodeHints: postNodes(post).map((node) => ({
                node_id: node.node_id, kind: node.kind, attribution_json: node.attribution_json,
              })),
              anchorIds: postNodes(post).map((node) => node.node_id).filter((id) => typeof id === 'string'),
              draft: draft,
              focusNonce: focusNonce,
              onDraftChange: changeDraft,
              onSaved: (postId, txId) => handleSaved(postId, txId),
              onCancel: exit,
              staleBaseMessage: 'This post changed elsewhere, so your edit was not saved. Close Essay mode and reopen it to load the latest content before editing.',
            })
            : null),
        loadNotice && phase === 'ready'
          ? h('div', { className: 'stet-essayStatus', 'data-stet-essay-state': 'notice', role: 'status' },
            h('span', { className: 'stet-essayStatusText' }, loadNotice),
            h('button', { type: 'button', className: 'stet-btn stet-btnQuiet', onClick: () => setLoadNotice(null) }, 'Dismiss'))
          : null,
        phase === 'ready'
          ? h('div', {
            className: 'stet-essayStatus',
            'data-stet-essay-state': saveState === 'error' ? 'error' : saveState,
            role: saveState === 'error' ? 'alert' : 'status',
            'aria-live': 'polite',
          },
            h('span', { className: 'stet-essayStatusText', 'data-stet-essay-dirty': dirty ? 'true' : 'false' }, statusText),
            dirty && saveState !== 'saving'
              ? h('button', { type: 'button', className: 'stet-btn stet-btnQuiet', onClick: exit }, 'Discard edits')
              : null)
          : null,
        phase === 'ready'
          ? h('div', { className: 'stet-essayFeedback' },
            h('input', {
              className: 'stet-essayFeedbackInput',
              type: 'text',
              'aria-label': 'Feedback focus',
              'data-stet-essay-feedback-input': '',
              placeholder: needsSaveBeforeFeedback ? 'Save first to ask for feedback on the snapshot' : 'Ask for feedback\u2026 (what should the agent look at?)',
              value: instruction,
              disabled: !canAsk || feedbackState === 'sending',
              onChange: (event) => setInstruction(event.target.value),
              onKeyDown: (event) => {
                if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
                  event.preventDefault()
                  void sendFeedback()
                }
              },
            }),
            h('button', {
              type: 'button',
              className: 'stet-btn stet-btnPrimary',
              'data-stet-essay-feedback-submit': '',
              disabled: !canAsk || feedbackState === 'sending',
              title: needsSaveBeforeFeedback ? 'Save the essay first; feedback is requested on the saved snapshot' : 'Ask the agent for feedback on the saved snapshot. The editor is not touched.',
              onClick: () => { void sendFeedback() },
            }, feedbackState === 'sending' ? 'Sending\u2026' : 'Request feedback'))
          : null,
        feedbackMessage && phase === 'ready'
          ? h('div', {
            className: 'stet-essayStatus',
            'data-stet-essay-state': feedbackState === 'error' ? 'error' : feedbackState,
            role: feedbackState === 'error' ? 'alert' : 'status',
          },
            h('span', { className: 'stet-essayStatusText', 'data-stet-essay-feedback-state': feedbackState }, feedbackMessage))
          : null))
  }

  return { EssayButton, EssayPanel, enter, essayCall, store }
}

function shortPath(path) {
  const parts = String(path).split('/')
  return parts.length > 2 ? '\u2026/' + parts.slice(-2).join('/') : path
}
