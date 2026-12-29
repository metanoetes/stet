// The WP3 live composer: a real CodeMirror 6 view bound to an Automerge post document through the
// WP1 primitives, with the @stet/trace sensor attached only while this composer is mounted.
//
// Only one composer target may be active in the page. Everything here is created in the mount effect
// and torn down in its cleanup: EditorState/View, the Automerge session, the pulse attachment
// (listeners + timers), and the request outbox. Nothing is global except the test-only debug handle.

import { Compartment, EditorState, StateEffect } from '@codemirror/state'
import { Decoration, EditorView, ViewPlugin, keymap, placeholder } from '@codemirror/view'
import { defaultKeymap, history, historyKeymap } from '@codemirror/commands'
import { markdown } from '@codemirror/lang-markdown'
import {
  attachStetEditor,
  ensureReady,
  getDocHeads,
  initDoc,
  loadDoc,
  mintNodeId,
  plainAnchors,
  readDeletedAnchorPassages,
  readDocHistoryFrames,
  saveDoc,
  stetExtensions,
} from '@stet/trace/codemirror'
import { attachTrace } from '@stet/trace'
import { attachTraceToStetEditor } from '@stet/trace/stet-codemirror-trace'
import { createOptionalCjkCm6Extension } from '../../../packages/ui-shared/src/cjk-bridge.js'

export { attachTrace as attachPromptTrace }

export function getActiveComposer() {
  return activeComposer
}

const RETRY_DELAY_MS = 1500

let activeComposer = null
let composerIdSeed = 0
const debugEnabled = typeof window !== 'undefined' && window.__DSH_STET_TEST__ === true

function hexId(bytes) {
  const out = []
  try {
    const buffer = new Uint8Array(bytes)
    globalThis.crypto.getRandomValues(buffer)
    for (let i = 0; i < bytes; i += 1) out.push(buffer[i].toString(16).padStart(2, '0'))
    return out.join('')
  } catch (err) {
    for (let i = 0; i < bytes; i += 1) out.push(Math.floor(Math.random() * 256).toString(16).padStart(2, '0'))
    return out.join('')
  }
}

/**
 * The composer's pulse outbox. PulseSession's sink is synchronous and boolean, while ingestPulse is
 * an async HTTP call: accept() takes ownership of a canonical batch synchronously and drain() sends
 * queued batches in order, awaiting each one. A failed send stays at the head of the queue so the
 * same batch (same batch_seq, same events) is retried instead of being silently dropped.
 *
 * Batches can be produced before their post exists (a new root is created only on submit). While
 * `binding` is null, batches queue but never leave the browser. setBinding() then fills in the
 * created post id and, for a new root, the created post's first node as the live anchor.
 */
export function createPulseBridge(callHost) {
  let binding = null
  const queue = []
  let draining = null
  let retryTimer = null
  let disposed = false
  let listeners = { change: null, sent: null }
  const stats = { batches: 0, events: 0, sent: 0, pending: 0, error: null }

  const snapshot = () => ({ ...stats })
  const notify = () => {
    if (listeners.change) {
      try { listeners.change(snapshot()) } catch (err) { /* a status listener must not break capture */ }
    }
  }

  function scheduleRetry() {
    if (disposed || retryTimer !== null) return
    retryTimer = setTimeout(() => {
      retryTimer = null
      if (binding) void drain()
    }, RETRY_DELAY_MS)
  }

  function accept(batch) {
    if (disposed) return false
    const copy = {
      ...batch,
      events: batch.events.map((event) => ({ ...event })),
      dropped: (batch.dropped || []).map((range) => ({ ...range })),
    }
    queue.push(copy)
    stats.batches += 1
    stats.events += copy.events.length
    stats.pending = queue.length
    notify()
    if (binding) Promise.resolve().then(() => { void drain() })
    return true
  }

  function normalize(batch) {
    const out = { ...batch, events: batch.events.map((event) => ({ ...event })) }
    out.doc_id = binding.postId
    out.events = out.events.map((event) => ({
      ...event,
      doc_id: binding.postId,
      node_id: binding.anchorNodeId ? binding.anchorNodeId : event.node_id,
    }))
    return out
  }

  function drain() {
    if (draining) return draining
    draining = (async () => {
      try {
        while (queue.length > 0) {
          if (!binding) return true
          const batch = normalize(queue[0])
          try {
            const value = await callHost('ingestPulse', { post_id: binding.postId, batch: batch })
            queue.shift()
            stats.sent += 1
            stats.pending = queue.length
            stats.error = null
            notify()
            if (listeners.sent) {
              try { listeners.sent(batch, value) } catch (err) { /* refresh must not break the drain */ }
            }
          } catch (err) {
            stats.error = err && err.message ? err.message : String(err)
            stats.pending = queue.length
            notify()
            scheduleRetry()
            return false
          }
        }
        return true
      } finally {
        draining = null
      }
    })()
    return draining
  }

  return {
    accept: accept,
    drain: drain,
    snapshot: snapshot,
    setListeners(next) { listeners = next || { change: null, sent: null } },
    setBinding(next) {
      binding = next || null
      if (binding && queue.length > 0) Promise.resolve().then(() => { void drain() })
    },
    getBinding() { return binding },
    dispose() {
      disposed = true
      if (retryTimer !== null) {
        clearTimeout(retryTimer)
        retryTimer = null
      }
    },
  }
}

/**
 * @param {typeof import('react')} React
 * @param {{ callHost: Function, errorMessage: (error: unknown) => string, firstNodeOfPost: (postId: string) => Promise<string | null> }} helpers
 */
export function createComposer(React, helpers) {
  const h = React.createElement
  const { useState, useEffect, useRef } = React
  const { callHost, errorMessage, firstNodeOfPost } = helpers

  function Composer(props) {
    const composerKey = props.composerKey
    const parentId = props.parentId
    const mode = props.mode === 'edit' || props.mode === 'root' || props.mode === 'reply'
      ? props.mode
      : parentId === null ? 'root' : 'reply'
    const isEdit = mode === 'edit'
    const isRoot = mode === 'root'
    const draft = typeof props.draft === 'string' ? props.draft : ''
    const focusNonce = props.focusNonce
    const onCancel = props.onCancel
    const onPosted = props.onPosted
    const editPostId = isEdit
      ? (typeof props.postId === 'string' && props.postId
        ? props.postId
        : typeof props.docId === 'string' && props.docId ? props.docId : null)
      : null
    const docChoices = Array.isArray(props.docChoices) ? props.docChoices : []
    const injectCandidates = []
    const seenInjectIds = new Set()
    for (const choice of docChoices) {
      if (!choice || typeof choice.post_id !== 'string' || typeof choice.text !== 'string') continue
      if (choice.text.trim() === '') continue
      if (isEdit && choice.post_id === editPostId) continue
      if (seenInjectIds.has(choice.post_id)) continue
      seenInjectIds.add(choice.post_id)
      injectCandidates.push(choice)
    }

    const [ready, setReady] = useState(false)
    const [busy, setBusy] = useState(false)
    const [error, setError] = useState(null)
    const [initError, setInitError] = useState(null)
    const [attempt, setAttempt] = useState(0)
    const [pulseInfo, setPulseInfo] = useState({ batches: 0, events: 0, sent: 0, pending: 0, error: null })
    const [injectOpen, setInjectOpen] = useState(false)
    const [injectSelected, setInjectSelected] = useState({})

    const hostRef = useRef(null)
    const editorRef = useRef(null)
    const attachmentRef = useRef(null)
    const bridgeRef = useRef(null)
    const editableRef = useRef(null)
    const mountedRef = useRef(true)
    const latest = useRef(props)
    latest.current = props

    const idRef = useRef(null)
    if (idRef.current === null) {
      composerIdSeed += 1
      idRef.current = 'stet-composer-' + composerIdSeed
    }
    const inputId = idRef.current
    const hintId = inputId + '-hint'

    // ---- mount / teardown: the one live CM6 + Automerge + pulse stack -------------------------
    useEffect(() => {
      let cancelled = false
      mountedRef.current = true
      setReady(false)
      setInitError(null)
      setError(null)

      const release = () => {
        const attachment = attachmentRef.current
        attachmentRef.current = null
        if (attachment) {
          try { attachment.detach() } catch (err) { /* view may already be gone */ }
        }
        const editor = editorRef.current
        editorRef.current = null
        if (editor) {
          try { editor.dispose() } catch (err) { /* dispose is best-effort at teardown */ }
        }
        const bridge = bridgeRef.current
        bridgeRef.current = null
        if (bridge) {
          // detach() above may have flushed one last 'detach' batch into the outbox; try it once
          // more even though no UI remains. Retry timers are stopped by dispose().
          try { void bridge.drain() } catch (err) { /* ignore */ }
          try { bridge.dispose() } catch (err) { /* ignore */ }
        }
        editableRef.current = null
        if (activeComposer && activeComposer.editor === editor) activeComposer = null
      }

      const boot = async () => {
        try {
          await ensureReady()
          if (cancelled) return

          const anchorIds = Array.isArray(latest.current.anchorIds) ? latest.current.anchorIds : []
          let mintIndex = 0
          const mint = () => {
            const seeded = anchorIds[mintIndex]
            mintIndex += 1
            return typeof seeded === 'string' && seeded ? seeded : mintNodeId()
          }

          // The pulse doc id must be an existing post id whenever a batch can be sent. A reply uses
          // the parent post and seeds its anchors from that post's existing node ids. A new root has
          // no post yet: it buffers under a local id until createPost returns.
          const pulseDocId = typeof latest.current.docId === 'string' && latest.current.docId
            ? latest.current.docId
            : 'draft-' + hexId(12)

          const docRef = { doc: initDoc(pulseDocId) }
          const bridge = createPulseBridge(callHost)
          bridgeRef.current = bridge
          bridge.setListeners({
            change: (stats) => { if (!cancelled) setPulseInfo(stats) },
            sent: () => {
              if (!cancelled && typeof latest.current.onPulseIngested === 'function') {
                latest.current.onPulseIngested()
              }
            },
          })
          if (!isRoot) bridge.setBinding({ postId: pulseDocId })

          const editable = new Compartment()
          editableRef.current = editable
          const transactionLog = []
          const extensions = [
            stetExtensions({ mint: mint }),
            history(),
            markdown(),
            ...createOptionalCjkCm6Extension({ StateEffect, Decoration, ViewPlugin }),
            keymap.of([...defaultKeymap, ...historyKeymap]),
            EditorView.lineWrapping,
            placeholder(mode === 'root' ? 'Write the first post\u2026' : mode === 'edit' ? 'Edit this post\u2026' : 'Write a reply\u2026'),
            editable.of(EditorView.editable.of(true)),
            EditorView.contentAttributes.of({
              'aria-label': mode === 'root' ? 'New thread text' : mode === 'edit' ? 'Edit post text' : 'Reply text',
              'aria-describedby': hintId,
              spellcheck: 'true',
            }),
            EditorView.updateListener.of((update) => {
              if (debugEnabled) {
                for (const transaction of update.transactions) {
                  transactionLog.push({
                    docChanged: transaction.docChanged,
                    paste: transaction.isUserEvent('input.paste'),
                  })
                }
              }
              if (!update.docChanged) return
              if (typeof latest.current.onDraftChange === 'function') {
                latest.current.onDraftChange(update.state.doc.toString())
              }
            }),
          ]
          const view = new EditorView({ state: EditorState.create({ extensions: extensions }), parent: hostRef.current })
          const editor = attachStetEditor(docRef, view)
          editorRef.current = editor

          const initial = typeof latest.current.draft === 'string' ? latest.current.draft : ''
          if (initial !== '') {
            // Restoring a kept draft (for example after Reader Mode) is a fresh attach: restore its
            // text and anchors without manufacturing pulse events for text the author did not type now.
            view.dispatch({ changes: { from: 0, insert: initial }, userEvent: 'input.type' })
          }

          const attachment = attachTraceToStetEditor(editor, {
            docId: pulseDocId,
            batchSchema: 'stet.pulse.batch.v1',
            sink: (batch) => bridge.accept(batch),
            flushIntervalUs: 1_000_000,
            captureClipboardText: false,
          })
          attachmentRef.current = attachment
          activeComposer = { editor: editor, attachment: attachment, bridge: bridge, transactions: transactionLog }

          if (!cancelled) setReady(true)
        } catch (err) {
          release()
          if (!cancelled) setInitError(errorMessage(err))
        }
      }

      void boot()

      return () => {
        cancelled = true
        mountedRef.current = false
        release()
      }
    }, [attempt])

    // While a submit is in flight the editor is read-only, so the text that is posted is the text
    // the pulse batch describes. On failure it becomes editable again with the draft untouched.
    useEffect(() => {
      if (!ready) return
      const editor = editorRef.current
      const editable = editableRef.current
      if (!editor || !editable) return
      try {
        editor.view.dispatch({ effects: editable.reconfigure(EditorView.editable.of(!busy)) })
      } catch (err) { /* the view may be mid-teardown */ }
    }, [busy, ready])

    useEffect(() => {
      if (!ready) return
      const editor = editorRef.current
      if (!editor) return
      try { editor.view.focus() } catch (err) { /* focus is best-effort */ }
    }, [focusNonce, ready])

    const submit = async () => {
      if (busy) return
      const editor = editorRef.current
      const attachment = attachmentRef.current
      const bridge = bridgeRef.current
      if (!editor || !attachment || !bridge) {
        setError(initError || 'The live editor is not ready yet.')
        return
      }
      const text = editor.view.state.doc.toString()
      if (!isEdit && text.trim() === '') {
        setError('Write something first.')
        return
      }
      setBusy(true)
      setError(null)
      try {
        // Collect everything the sensor has buffered into the outbox. This is synchronous: the
        // canonical batch is formed by PulseSession itself (close_reason 'manual').
        attachment.session.flush('manual')

        if (mode !== 'root') {
          // A reply or an edit always sends its pulse batch before createPost / updatePost.
          const sent = await bridge.drain()
          if (!sent) {
            if (mountedRef.current) {
              setError('Pulse data could not be saved, so this post was not ' + (isEdit ? 'updated' : 'sent') + '. ' + (bridge.snapshot().error || 'Try again.'))
            }
            return
          }
        }

        if (isEdit) {
          const hints = Array.isArray(latest.current.nodeHints) ? latest.current.nodeHints : []
          const hintsById = new Map()
          for (const hint of hints) {
            if (hint && typeof hint.node_id === 'string') hintsById.set(hint.node_id, hint)
          }
          const nodes = editor.paragraphs().map((entry, index) => {
            const nodeText = editor.view.state.doc.sliceString(entry.start, entry.end)
            const hint = hintsById.get(entry.id)
            const kind = hint && (hint.kind === 'heading' || hint.kind === 'paragraph')
              ? hint.kind
              : (/^#{1,6}\s/.test(nodeText) ? 'heading' : 'paragraph')
            return {
              node_id: entry.id,
              ordinal: index,
              kind: kind,
              text: nodeText,
              attribution_json: hint && typeof hint.attribution_json === 'string' && hint.attribution_json
                ? hint.attribution_json
                : '[]',
            }
          })
          const updated = await callHost('updatePost', {
            post_id: editPostId,
            base_tx_id: latest.current.baseTxId === undefined ? null : latest.current.baseTxId,
            text: text,
            nodes: nodes,
          })
          const newTxId = updated && (typeof updated.tx_id === 'number' || typeof updated.tx_id === 'string')
            ? updated.tx_id
            : null
          if (newTxId === null) throw new Error('The Stet host did not return the new transaction id.')
          // Await the caller's follow-up (for example Essay mode writing the Markdown file) before
          // clearing busy: otherwise a second Save can overlap it with the same base tx/file hash.
          if (typeof latest.current.onSaved === 'function') await latest.current.onSaved(editPostId, newTxId)
          return
        }

        const created = await callHost('createPost', {
          parent_post_id: parentId === null ? null : parentId,
          text: text,
        })
        const postId = created && typeof created.post_id === 'string' ? created.post_id : null
        if (!postId) throw new Error('The Stet host did not return the new post id.')

        let warning = null
        if (isRoot) {
          // The root did not exist while the author typed: bind the queued batches to its id now,
          // anchored to the created post's first live node when the host exposes one.
          let anchorNodeId = null
          try { anchorNodeId = await firstNodeOfPost(postId) } catch (err) { anchorNodeId = null }
          bridge.setBinding({ postId: postId, anchorNodeId: anchorNodeId || null })
          const sent = await bridge.drain()
          if (!sent) warning = bridge.snapshot().error || 'The pulse batch was rejected.'
        }

        onPosted(postId, warning)
      } catch (err) {
        if (mountedRef.current) {
          if (isEdit && err && err.code === 'stale_base') {
            setError(typeof latest.current.staleBaseMessage === 'string' && latest.current.staleBaseMessage
              ? latest.current.staleBaseMessage
              : 'This post changed elsewhere since you opened this tab. Your edit was not saved \u2014 refresh the thread and reopen this document tab to load the latest version.')
          } else {
            setError(errorMessage(err))
          }
        }
      } finally {
        if (mountedRef.current) setBusy(false)
      }
    }

    const toggleInjectChoice = (postId) => {
      setInjectSelected((previous) => {
        if (previous[postId]) {
          const next = { ...previous }
          delete next[postId]
          return next
        }
        return { ...previous, [postId]: true }
      })
    }

    const insertInjected = () => {
      const editor = editorRef.current
      if (!editor) return
      const chosen = injectCandidates.filter((choice) => injectSelected[choice.post_id])
      if (chosen.length === 0) return
      const insert = chosen.map((choice) => choice.text).join('\n\n')
      const view = editor.view
      const selection = view.state.selection && view.state.selection.main
      const from = selection && Number.isFinite(selection.from) ? selection.from : view.state.doc.length
      const to = selection && Number.isFinite(selection.to) ? selection.to : view.state.doc.length
      try {
        // One transaction for the whole injection: one undo entry, one update event.
        view.dispatch({
          changes: { from: from, to: to, insert: insert },
          selection: { anchor: from + insert.length },
          scrollIntoView: true,
          userEvent: 'input.paste',
        })
      } catch (err) {
        setError('Could not inject the selected documents: ' + errorMessage(err))
        return
      }
      setInjectSelected({})
      setInjectOpen(false)
    }

    const injectChosenCount = injectCandidates.reduce(
      (count, choice) => count + (injectSelected[choice.post_id] ? 1 : 0), 0)
    const submitLabel = isEdit ? (busy ? 'Saving\u2026' : 'Save') : (busy ? 'Posting\u2026' : 'Post')
    const composerLabel = mode === 'root' ? 'New thread' : isEdit ? 'Edit document' : 'Reply to this post'
    const composerHint = mode === 'root'
      ? 'Live CodeMirror + Automerge. Your first pulse batch is attached to the new root once it exists.'
      : isEdit
        ? 'Live CodeMirror + Automerge. Save appends a new change against the revision this tab was opened at; pulse timing is stored with this post.'
        : 'Live CodeMirror + Automerge. Keystroke timing is recorded only while this composer is open; it is stored with the post you are replying to.'

    const pulseStat = initError
      ? 'Live editor could not start: ' + initError
      : !ready
        ? 'Starting the live editor\u2026'
        : pulseInfo.error
          ? 'Pulse not saved \u2014 ' + pulseInfo.error
          : pulseInfo.events === 0
            ? 'Trace ready \u00b7 live CodeMirror + Automerge \u00b7 only this composer records keystrokes'
            : 'Trace live \u00b7 ' + pulseInfo.events + ' ' + (pulseInfo.events === 1 ? 'event' : 'events') +
              ' \u00b7 ' + pulseInfo.sent + ' ' + (pulseInfo.sent === 1 ? 'batch' : 'batches') + ' sent' +
              (pulseInfo.pending > 0 ? ' \u00b7 ' + pulseInfo.pending + ' pending' : '')

    return h('form', {
      className: 'stet-composer',
      'data-stet-composer': isEdit ? 'edit:' + editPostId : isRoot ? 'new-thread' : parentId,
      'data-stet-composer-mode': mode,
      onSubmit: (event) => {
        event.preventDefault()
        void submit()
      },
    },
      h('p', { className: 'stet-composerLabel' }, composerLabel),
      h('p', { className: 'stet-composerHint', id: hintId }, composerHint),
      h('div', { className: 'stet-cmHost', ref: hostRef, 'data-stet-editor-host': '' }),
      h('div', { className: 'stet-injectRow' },
        h('button', {
          type: 'button',
          className: 'stet-btn stet-btnQuiet',
          'aria-expanded': injectOpen,
          'aria-controls': hintId + '-inject',
          disabled: busy || !ready,
          onClick: () => setInjectOpen((value) => !value),
        }, 'Inject document'),
        injectOpen
          ? h('div', { className: 'stet-injectPanel', id: hintId + '-inject', role: 'group', 'aria-label': 'Inject document' },
            injectCandidates.length === 0
              ? h('p', { className: 'stet-injectEmpty' }, 'No other documents to inject.')
              : h(React.Fragment, null,
                h('ul', { className: 'stet-injectList' },
                  injectCandidates.map((choice) => h('li', { key: choice.post_id },
                    h('label', { className: 'stet-injectChoice' },
                      h('input', {
                        type: 'checkbox',
                        checked: !!injectSelected[choice.post_id],
                        onChange: () => toggleInjectChoice(choice.post_id),
                      }),
                      h('span', { className: 'stet-injectChoiceTitle' }, choice.title || choice.post_id))))),
                h('div', { className: 'stet-injectActions' },
                  h('button', {
                    type: 'button',
                    className: 'stet-btn stet-btnPrimary',
                    disabled: injectChosenCount === 0,
                    onClick: insertInjected,
                  }, 'Insert'))))
          : null),
      initError
        ? h('div', { className: 'stet-composerError', role: 'alert' },
          h('span', null, 'The live editor could not start: ' + initError),
          h('button', {
            type: 'button',
            className: 'stet-btn stet-btnQuiet',
            onClick: () => { setAttempt((value) => value + 1) },
          }, 'Retry editor'))
        : null,
      h('div', { className: 'stet-composerBar' },
        h('span', {
          className: 'stet-pulseStat',
          role: 'status',
          'aria-live': 'polite',
          'data-stet-pulse-error': pulseInfo.error ? 'true' : 'false',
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
            disabled: busy || !ready || (!isEdit && draft.trim() === ''),
          }, submitLabel))),
      error ? h('p', { className: 'stet-composerError', role: 'alert' }, error) : null)
  }

  return {
    Composer: Composer,
    getActive: () => activeComposer,
    bridge: createPulseBridge,
  }
}

/* ------------------------------------------------ v8 Essay Workbench Editor */

/**
 * Outbox for v8 `@stet/trace` batches + CodeMirror 6 Layer-1 text deltas
 * -> `callFieldHost('ingest_trace', { batch, seal_open_burst? })`.
 */
export function createV8TraceBridge(callFieldHost, docId, options = {}) {
  const queue = []
  const pendingEdits = []
  let editOrder = 0
  let nextSyntheticBatchSeq = 100000
  let editFlushTimer = null
  let sealIdleTimer = null
  let hasUnsealedActivity = false
  let draining = null
  let retryTimer = null
  let disposed = false
  let onStats = null
  let onBurstChange = null
  const editFlushDelayMs = Number.isFinite(options.editFlushDelayMs) && options.editFlushDelayMs >= 0
    ? options.editFlushDelayMs
    : 400
  const burstSealIdleMs = Number.isFinite(options.burstSealIdleMs) && options.burstSealIdleMs >= 0
    ? options.burstSealIdleMs
    : 8200
  const sessionTag = `cm6_l1_${Math.random().toString(36).slice(2, 10)}`

  const stats = {
    batches: 0,
    events: 0,
    sent: 0,
    pending: 0,
    acceptedEvents: 0,
    burstCount: 0,
    burstNodeCount: 0,
    burstMemeCount: 0,
    burstActive: false,
    traceSummary: null,
    error: null,
  }

  const snapshot = () => ({ ...stats })
  const notify = () => {
    if (typeof onStats === 'function') {
      try { onStats(snapshot()) } catch { /* ignore listener failure */ }
    }
  }
  const setBurstActive = (next) => {
    const flag = Boolean(next)
    if (stats.burstActive === flag) return
    stats.burstActive = flag
    if (typeof onBurstChange === 'function') {
      try { onBurstChange(flag) } catch { /* ignore listener failure */ }
    }
    notify()
  }

  function clearEditFlushTimer() {
    if (editFlushTimer !== null) {
      clearTimeout(editFlushTimer)
      editFlushTimer = null
    }
  }

  function clearSealIdleTimer() {
    if (sealIdleTimer !== null) {
      clearTimeout(sealIdleTimer)
      sealIdleTimer = null
    }
  }

  function nowHwTsUs() {
    const ms = typeof performance !== 'undefined' && typeof performance.now === 'function'
      ? performance.now()
      : Date.now()
    return Math.max(1, Math.round(ms * 1000))
  }

  function armSealIdleTimer() {
    if (disposed || !docId || burstSealIdleMs <= 0) return
    clearSealIdleTimer()
    sealIdleTimer = setTimeout(() => {
      sealIdleTimer = null
      if (disposed || !hasUnsealedActivity) return
      flushPendingEdits('manual', true)
    }, burstSealIdleMs)
    if (sealIdleTimer && typeof sealIdleTimer.unref === 'function') {
      sealIdleTimer.unref()
    }
  }

  function scheduleRetry() {
    if (disposed || retryTimer !== null) return
    retryTimer = setTimeout(() => {
      retryTimer = null
      void drain()
    }, RETRY_DELAY_MS)
    if (retryTimer && typeof retryTimer.unref === 'function') {
      retryTimer.unref()
    }
  }

  function mergePendingEdits(baseEvents, sessionId) {
    const l0List = (baseEvents || []).map((event, idx) => ({
      ...event,
      doc_id: docId,
      _mergeOrder: idx,
    }))
    if (pendingEdits.length === 0) {
      return l0List.map(({ _mergeOrder, ...rest }) => rest)
    }
    const drained = pendingEdits.splice(0, pendingEdits.length).map((entry) => ({
      session_id: sessionId,
      doc_id: docId,
      node_id: entry.node_id,
      block_id: entry.node_id,
      hw_ts_us: entry.hw_ts_us,
      edit: entry.edit,
      ...(entry.block_text !== undefined ? { block_text: entry.block_text } : {}),
      ...(entry.signals ? { signals: entry.signals } : {}),
      ...(entry.modality ? { modality: entry.modality } : {}),
      _mergeOrder: 1000000 + entry._order,
    }))
    // Propagate `quoted_source` / `dictation` modality onto matching L0 `paste` / `compositionend`
    // events in the same transaction window so `captureClipboardText: false` never inflates `paste_ratio`.
    for (const l0 of l0List) {
      if (l0.modality) continue
      if (l0.kind === 'paste' || l0.kind === 'compositionend' || l0.kind === 'beforeinput') {
        const match = drained.find(
          (ed) => ed.modality
            && (ed.modality === 'quoted_source' || ed.modality === 'dictation')
            && Math.abs((Number(ed.hw_ts_us) || 0) - (Number(l0.hw_ts_us) || 0)) <= 250_000,
        )
        if (match) l0.modality = match.modality
      }
    }
    const combined = [...l0List, ...drained].sort(
      (a, b) => (Number(a.hw_ts_us) || 0) - (Number(b.hw_ts_us) || 0)
        || a._mergeOrder - b._mergeOrder,
    )
    return combined.map(({ _mergeOrder, ...rest }, idx) => ({
      ...rest,
      seq: idx + 1,
    }))
  }

  function enqueueBatch(normalized, sealOpenBurst = false) {
    if (disposed) return false
    queue.push({ batch: normalized, sealOpenBurst })
    stats.batches += 1
    stats.events += normalized.events.length
    stats.pending = queue.length
    notify()
    Promise.resolve().then(() => { void drain() })
    return true
  }

  function flushPendingEdits(closeReason = 'interval', forceSeal = false, batchModality = undefined) {
    clearEditFlushTimer()
    if (disposed || !docId) return false
    if (pendingEdits.length === 0 && !forceSeal) return false
    const hwUs = nowHwTsUs()
    const events = mergePendingEdits([], sessionTag)
    const seal = forceSeal || closeReason === 'blur' || closeReason === 'manual' || closeReason === 'detach'
    if (seal) {
      hasUnsealedActivity = false
      clearSealIdleTimer()
      setBurstActive(false)
    }
    if (events.length === 0 && !seal) return false
    nextSyntheticBatchSeq += 1
    enqueueBatch({
      schema: 'stet.trace.batch.v1',
      session_id: sessionTag,
      doc_id: docId,
      batch_seq: nextSyntheticBatchSeq,
      adapter: 'codemirror6',
      flushed_at_hw_us: hwUs,
      close_reason: closeReason,
      events,
      dropped: [],
      ...(batchModality ? { modality: batchModality } : {}),
    }, seal)
    return true
  }

  function recordEdit({
    blockId,
    inserted = '',
    deleted = '',
    blockText,
    hwTsUs,
    signals,
    modality,
  } = {}) {
    if (disposed || !docId) return false
    const ins = String(inserted ?? '')
    const del = String(deleted ?? '')
    if (ins.length === 0 && del.length === 0 && !signals?.undo && !signals?.redo) {
      return false
    }
    editOrder += 1
    pendingEdits.push({
      node_id: typeof blockId === 'string' && blockId ? blockId : 'b_0',
      hw_ts_us: Number.isFinite(hwTsUs) && hwTsUs > 0 ? Math.round(hwTsUs) : nowHwTsUs(),
      edit: { inserted: ins, deleted: del },
      block_text: typeof blockText === 'string' ? blockText : undefined,
      signals: signals || undefined,
      modality: typeof modality === 'string' && modality ? modality : undefined,
      _order: editOrder,
    })
    hasUnsealedActivity = true
    setBurstActive(true)
    if (editFlushTimer === null) {
      editFlushTimer = setTimeout(() => {
        editFlushTimer = null
        flushPendingEdits('interval', false)
      }, editFlushDelayMs)
      if (editFlushTimer && typeof editFlushTimer.unref === 'function') {
        editFlushTimer.unref()
      }
    }
    armSealIdleTimer()
    return true
  }

  function accept(batch) {
    if (disposed || !docId) return false
    clearEditFlushTimer()
    const sessId = batch.session_id || sessionTag
    const mergedEvents = mergePendingEdits(batch.events || [], sessId)
    const closeReason = batch.close_reason || 'interval'
    const seal = closeReason === 'blur' || closeReason === 'manual' || closeReason === 'detach'
    if (seal) {
      hasUnsealedActivity = false
      clearSealIdleTimer()
      setBurstActive(false)
    } else if (mergedEvents.length > 0) {
      hasUnsealedActivity = true
      setBurstActive(true)
      armSealIdleTimer()
    }
    const normalized = {
      ...batch,
      doc_id: docId,
      events: mergedEvents,
      dropped: (batch.dropped || []).map((range) => ({ ...range })),
    }
    enqueueBatch(normalized, seal)
    return true
  }

  function drain() {
    if (draining) return draining
    draining = (async () => {
      try {
        while (queue.length > 0) {
          const item = queue[0]
          try {
            const payload = item.sealOpenBurst
              ? { batch: item.batch, seal_open_burst: true }
              : { batch: item.batch }
            const res = await callFieldHost('ingest_trace', payload)
            queue.shift()
            stats.sent += 1
            stats.pending = queue.length
            stats.error = null
            if (res && typeof res === 'object') {
              if (Number.isFinite(Number(res.accepted_events))) {
                stats.acceptedEvents += Number(res.accepted_events)
              }
              if (Number.isFinite(Number(res.burst_count))) {
                stats.burstCount = Number(res.burst_count)
              }
              if (Array.isArray(res.burst_node_ids)) {
                stats.burstNodeCount = res.burst_node_ids.length
              }
              if (Array.isArray(res.meme_node_ids)) {
                stats.memeNodeCount = res.meme_node_ids.length
              }
              if (res.trace_summary) stats.traceSummary = res.trace_summary
            }
            notify()
          } catch (err) {
            stats.error = err && err.message ? err.message : String(err)
            stats.pending = queue.length
            notify()
            scheduleRetry()
            return false
          }
        }
        return true
      } finally {
        draining = null
      }
    })()
    return draining
  }

  return {
    accept,
    recordEdit,
    flushPendingEdits,
    drain,
    snapshot,
    isBurstActive: () => stats.burstActive,
    setStatsListener(fn) { onStats = fn },
    setBurstListener(fn) { onBurstChange = fn },
    dispose() {
      disposed = true
      clearEditFlushTimer()
      clearSealIdleTimer()
      setBurstActive(false)
      if (retryTimer !== null) {
        clearTimeout(retryTimer)
        retryTimer = null
      }
    },
  }
}

export const createV8PulseBridge = createV8TraceBridge

function uint8ArrayToBase64(bytes) {
  if (!(bytes instanceof Uint8Array) || bytes.byteLength === 0) return ''
  if (typeof Buffer !== 'undefined' && typeof Buffer.from === 'function') {
    return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString('base64')
  }
  let binary = ''
  const chunkSize = 0x8000
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const slice = bytes.subarray(i, i + chunkSize)
    binary += String.fromCharCode(...slice)
  }
  return typeof btoa === 'function' ? btoa(binary) : ''
}

export function base64ToUint8Array(base64) {
  if (typeof base64 !== 'string') return null
  const trimmed = base64.trim()
  if (!trimmed) return null
  try {
    if (typeof Buffer !== 'undefined' && typeof Buffer.from === 'function') {
      const buf = Buffer.from(trimmed, 'base64')
      return buf.byteLength > 0 ? new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength) : null
    }
    if (typeof atob === 'function') {
      const binary = atob(trimmed)
      if (!binary) return null
      const out = new Uint8Array(binary.length)
      for (let i = 0; i < binary.length; i += 1) out[i] = binary.charCodeAt(i)
      return out
    }
  } catch {
    return null
  }
  return null
}

/**
 * Extract cut-and-paste `born === 'move'` lineage map (`{ [currentBlockId]: originBlockId }`)
 * from the live Automerge CRDT anchors so `save_essay_draft` and `settle_edition` preserve block continuity.
 */
export function extractV8BlockMoves(editor) {
  const out = {}
  if (!editor || !editor.doc) return out
  let anchors = null
  try {
    anchors = plainAnchors(editor.doc)
  } catch {
    return out
  }
  if (!anchors || typeof anchors !== 'object') return out
  const paras = editor.paragraphs() || []
  for (const entry of paras) {
    const liveId = String(entry.id)
    let cur = liveId
    let origin = null
    const seen = new Set([cur])
    while (cur && anchors[cur] && anchors[cur].born === 'move' && typeof anchors[cur].parent === 'string') {
      const parentId = anchors[cur].parent
      if (!parentId || seen.has(parentId)) break
      seen.add(parentId)
      origin = parentId
      cur = parentId
    }
    if (origin && origin !== liveId) {
      out[liveId] = origin
    }
  }
  return out
}

/**
 * Compute a minimal single-range UTF-16 change `{ from, to, insert, deleted }` between `before`
 * and `after` without ever splitting a UTF-16 surrogate pair across the boundary.
 */
export function computeSurrogateSafeRange(before, after) {
  const a = String(before ?? '')
  const b = String(after ?? '')
  if (a === b) {
    return { from: a.length, to: a.length, insert: '', deleted: '' }
  }
  const minLen = Math.min(a.length, b.length)
  let prefix = 0
  while (prefix < minLen && a.charCodeAt(prefix) === b.charCodeAt(prefix)) {
    prefix += 1
  }
  let suffix = 0
  while (
    suffix < (minLen - prefix)
    && a.charCodeAt(a.length - 1 - suffix) === b.charCodeAt(b.length - 1 - suffix)
  ) {
    suffix += 1
  }
  const isHighSurrogate = (code) => code >= 0xd800 && code <= 0xdbff
  const isLowSurrogate = (code) => code >= 0xdc00 && code <= 0xdfff
  if (prefix > 0 && (isHighSurrogate(a.charCodeAt(prefix - 1)) || isHighSurrogate(b.charCodeAt(prefix - 1)))) {
    prefix -= 1
  }
  if (
    suffix > 0
    && (isLowSurrogate(a.charCodeAt(a.length - suffix)) || isLowSurrogate(b.charCodeAt(b.length - suffix)))
  ) {
    suffix -= 1
  }
  return {
    from: prefix,
    to: a.length - suffix,
    insert: b.slice(prefix, b.length - suffix),
    deleted: a.slice(prefix, a.length - suffix),
  }
}

export function isMarkdownBlockquoteText(text) {
  const trimmed = String(text ?? '').trim()
  if (!trimmed) return false
  let sawLine = false
  for (const rawLine of trimmed.split('\n')) {
    const line = rawLine.trimStart()
    if (!line) continue
    if (!line.startsWith('>')) return false
    sawLine = true
  }
  return sawLine
}

export function detectV8BlockKind(blockText) {
  const raw = typeof blockText === 'string' ? blockText : ''
  if (/^\s{0,3}(`{3,}|~{3,})/.test(raw)) return 'code'
  if (/^\s{0,3}#{1,6}(?:\s+|$)/.test(raw)) return 'heading'
  return 'paragraph'
}

export function extractV8EditorBlocks(editor, fallbackBlockId = 'b_0') {
  const text = editor.view.state.doc.toString()
  const paras = editor.paragraphs()
  if (!paras || paras.length === 0) {
    return [{
      block_id: fallbackBlockId,
      ordinal: 0,
      kind: 'paragraph',
      content: '',
    }]
  }
  return paras.map((entry, index) => {
    const blockText = text.slice(entry.start, entry.end)
    return {
      block_id: String(entry.id),
      ordinal: index,
      kind: detectV8BlockKind(blockText),
      content: blockText,
    }
  })
}

const V8_INLINE_FORMATS = {
  bold: { marker: '**', placeholder: 'bold' },
  italic: { marker: '*', placeholder: 'italic' },
  strikethrough: { marker: '~~', placeholder: 'strikethrough' },
  inlineCode: { marker: '`', placeholder: 'code' },
}

export function applyV8MarkdownFormat(view, kind) {
  if (!view || !view.state) return false
  const { state } = view
  const range = state.selection.main
  const from = range.from
  const to = range.to

  if (Object.prototype.hasOwnProperty.call(V8_INLINE_FORMATS, kind)) {
    const { marker, placeholder: fallback } = V8_INLINE_FORMATS[kind]
    const mLen = marker.length
    const selected = state.sliceDoc(from, to)

    const isSelectedWrapped = kind === 'italic'
      ? (selected.length >= 6 && selected.startsWith('***') && selected.endsWith('***'))
        || (selected.length >= 2 && selected.startsWith('*') && !selected.startsWith('**') && selected.endsWith('*') && !selected.endsWith('**'))
      : (selected.length >= mLen * 2 && selected.startsWith(marker) && selected.endsWith(marker))

    if (isSelectedWrapped) {
      const inner = selected.slice(mLen, selected.length - mLen)
      view.dispatch({
        changes: { from, to, insert: inner },
        selection: { anchor: from, head: from + inner.length },
        userEvent: 'input.type',
      })
      try { view.focus() } catch { /* ignore */ }
      return true
    }

    const before = from >= mLen ? state.sliceDoc(from - mLen, from) : ''
    const after = to + mLen <= state.doc.length ? state.sliceDoc(to, to + mLen) : ''
    const hasSurroundingMarker = kind === 'italic'
      ? before === '*' && after === '*' && (
        (from >= 3 && to + 3 <= state.doc.length && state.sliceDoc(from - 3, from) === '***' && state.sliceDoc(to, to + 3) === '***')
        || ((from < 2 || state.sliceDoc(from - 2, from) !== '**') && (to + 2 > state.doc.length || state.sliceDoc(to, to + 2) !== '**'))
      )
      : (before === marker && after === marker)

    if (hasSurroundingMarker) {
      view.dispatch({
        changes: { from: from - mLen, to: to + mLen, insert: selected },
        selection: { anchor: from - mLen, head: to - mLen },
        userEvent: 'input.type',
      })
      try { view.focus() } catch { /* ignore */ }
      return true
    }

    const inner = selected === '' ? fallback : selected
    view.dispatch({
      changes: { from, to, insert: `${marker}${inner}${marker}` },
      selection: { anchor: from + mLen, head: from + mLen + inner.length },
      userEvent: 'input.type',
    })
    try { view.focus() } catch { /* ignore */ }
    return true
  }

  const firstLine = state.doc.lineAt(from)
  const rawLastLine = to > from ? state.doc.lineAt(to) : firstLine
  const endLineNumber = (to > from && to === rawLastLine.from && rawLastLine.number > firstLine.number)
    ? rawLastLine.number - 1
    : rawLastLine.number

  const lines = []
  for (let n = firstLine.number; n <= endLineNumber; n += 1) {
    lines.push(state.doc.line(n))
  }

  const changes = []
  if (kind === 'indent') {
    for (const line of lines) {
      changes.push({ from: line.from, to: line.from, insert: '  ' })
    }
  } else if (kind === 'outdent') {
    for (const line of lines) {
      if (line.text.startsWith('  ')) {
        changes.push({ from: line.from, to: line.from + 2, insert: '' })
      } else if (line.text.startsWith(' ') || line.text.startsWith('\t')) {
        changes.push({ from: line.from, to: line.from + 1, insert: '' })
      }
    }
  } else if (kind === 'blockquote') {
    const allQuoted = lines.every((l) => /^\s{0,3}>\s?/.test(l.text))
    for (const line of lines) {
      const m = line.text.match(/^(\s{0,3}>\s?)/)
      if (allQuoted && m) {
        changes.push({ from: line.from, to: line.from + m[0].length, insert: '' })
      } else if (!m) {
        changes.push({ from: line.from, to: line.from, insert: '> ' })
      }
    }
  } else if (kind === 'bulletList') {
    const allBulleted = lines.every((l) => /^- /.test(l.text))
    for (const line of lines) {
      const bullet = line.text.match(/^- /)
      const numbered = line.text.match(/^\d+\.\s/)
      if (allBulleted && bullet) {
        changes.push({ from: line.from, to: line.from + bullet[0].length, insert: '' })
      } else if (numbered) {
        changes.push({ from: line.from, to: line.from + numbered[0].length, insert: '- ' })
      } else if (!bullet) {
        changes.push({ from: line.from, to: line.from, insert: '- ' })
      }
    }
  } else if (kind === 'numberedList') {
    const allNumbered = lines.every((l) => /^\d+\.\s/.test(l.text))
    lines.forEach((line, idx) => {
      const prefix = `${idx + 1}. `
      const bullet = line.text.match(/^- /)
      const numbered = line.text.match(/^\d+\.\s/)
      if (allNumbered && numbered) {
        changes.push({ from: line.from, to: line.from + numbered[0].length, insert: '' })
      } else if (bullet) {
        changes.push({ from: line.from, to: line.from + bullet[0].length, insert: prefix })
      } else if (numbered) {
        changes.push({ from: line.from, to: line.from + numbered[0].length, insert: prefix })
      } else {
        changes.push({ from: line.from, to: line.from, insert: prefix })
      }
    })
  } else {
    return false
  }

  if (changes.length === 0) {
    try { view.focus() } catch { /* ignore */ }
    return true
  }

  if (range.empty && changes.length === 1) {
    const ch = changes[0]
    const delLen = ch.to - ch.from
    const offsetInContent = Math.max(0, range.head - (firstLine.from + delLen))
    const nextHead = firstLine.from + ch.insert.length + offsetInContent
    view.dispatch({
      changes,
      selection: { anchor: nextHead, head: nextHead },
      userEvent: 'input.type',
    })
  } else {
    view.dispatch({
      changes,
      userEvent: 'input.type',
    })
  }
  try { view.focus() } catch { /* ignore */ }
  return true
}

/**
 * Mount the single active CodeMirror 6 + Automerge 3.5.0 + `@stet/trace` instance for a v8 Essay.
 */
export async function mountV8EssayEditor({
  parent,
  docId,
  initialText = '',
  anchorIds = [],
  initialBlocks = [],
  initialAutomergeBase64 = null,
  callFieldHost,
  onDocChange,
  onSaveShortcut,
  onPulseStats,
  onBurstActivityChange,
  onSelectionChange,
  placeholderText = 'Write notes, fragments, or drafts in Markdown…',
}) {
  await ensureReady()
  const pendingSeedIds = Array.isArray(anchorIds)
    ? anchorIds.filter((id) => typeof id === 'string' && id)
    : []
  const firstSeedId = pendingSeedIds[0] || 'b_0'
  const mint = () => pendingSeedIds.shift() || mintNodeId()

  let hydratedFromAutomerge = false
  let initialDoc = null
  const savedBytes = base64ToUint8Array(initialAutomergeBase64)
  if (savedBytes && savedBytes.byteLength > 0) {
    try {
      initialDoc = loadDoc(savedBytes)
      hydratedFromAutomerge = true
    } catch {
      initialDoc = null
      hydratedFromAutomerge = false
    }
  }
  if (!initialDoc) {
    initialDoc = initDoc(docId)
  }
  const docRef = { doc: initialDoc }
  const callbacks = {
    onDocChange: typeof onDocChange === 'function' ? onDocChange : null,
    onSaveShortcut: typeof onSaveShortcut === 'function' ? onSaveShortcut : null,
    onPulseStats: typeof onPulseStats === 'function' ? onPulseStats : null,
    onBurstActivityChange: typeof onBurstActivityChange === 'function' ? onBurstActivityChange : null,
    onSelectionChange: typeof onSelectionChange === 'function' ? onSelectionChange : null,
  }
  const bridge = createV8TraceBridge(callFieldHost, docId)
  if (callbacks.onPulseStats) bridge.setStatsListener(callbacks.onPulseStats)
  if (callbacks.onBurstActivityChange) bridge.setBurstListener(callbacks.onBurstActivityChange)

  let booting = true
  let applyingExternal = false
  let lastHasSelection = false
  let pendingDomModality = null
  let pendingDomModalityUntilMs = 0
  const extensions = [
    stetExtensions({ mint }),
    history(),
    markdown(),
    ...createOptionalCjkCm6Extension({ StateEffect, Decoration, ViewPlugin }),
    EditorView.domEventHandlers({
      beforeinput(ev) {
        if (ev && ev.inputType === 'insertFromDictation') {
          pendingDomModality = 'dictation'
          pendingDomModalityUntilMs = Date.now() + 250
        }
        return false
      },
      compositionend() {
        pendingDomModality = 'dictation'
        pendingDomModalityUntilMs = Date.now() + 250
        return false
      },
    }),
    keymap.of([
      {
        key: 'Mod-s',
        run: () => {
          if (typeof callbacks.onSaveShortcut === 'function') callbacks.onSaveShortcut()
          return true
        },
      },
      {
        key: 'Mod-b',
        run: (targetView) => applyV8MarkdownFormat(targetView, 'bold'),
      },
      {
        key: 'Mod-i',
        run: (targetView) => applyV8MarkdownFormat(targetView, 'italic'),
      },
      ...defaultKeymap,
      ...historyKeymap,
    ]),
    EditorView.lineWrapping,
    placeholder(placeholderText),
    EditorView.editable.of(true),
    EditorView.contentAttributes.of({
      'aria-label': 'Essay Markdown editor',
      spellcheck: 'true',
      'data-stet-v8-cm-content': docId,
    }),
    EditorView.updateListener.of((update) => {
      if (!booting && (update.selectionSet || update.docChanged)) {
        const sel = update.state.selection.main
        const hasSel = sel.from !== sel.to
        if (hasSel !== lastHasSelection) {
          lastHasSelection = hasSel
          if (typeof callbacks.onSelectionChange === 'function') {
            callbacks.onSelectionChange(hasSel)
          }
        }
      }
      if (booting || applyingExternal || !update.docChanged) return
      const nextDocText = update.state.doc.toString()
      try {
        const hwTsUs = Math.max(
          1,
          Math.round(
            (typeof performance !== 'undefined' && typeof performance.now === 'function'
              ? performance.now()
              : Date.now()) * 1000,
          ),
        )
        let isUndo = false
        let isRedo = false
        let isPaste = false
        let isCompose = false
        for (const tr of update.transactions) {
          if (tr.isUserEvent('undo')) isUndo = true
          else if (tr.isUserEvent('redo')) isRedo = true
          if (tr.isUserEvent('input.paste')) isPaste = true
          if (tr.isUserEvent('input.type.compose')) isCompose = true
        }
        let domModality = null
        if (pendingDomModality && Date.now() <= pendingDomModalityUntilMs) {
          domModality = pendingDomModality
        }
        pendingDomModality = null
        const paras = editor ? editor.paragraphs() : []
        update.changes.iterChanges((fromA, toA, fromB, _toB, inserted) => {
          const deletedStr = fromA < toA ? update.startState.doc.sliceString(fromA, toA) : ''
          const insertedStr = inserted.toString()
          const anchorPt = editor
            ? (editor.anchorPointAt(fromB) || editor.anchorPointAt(Math.max(0, fromB - 1)))
            : null
          const blockId = String(anchorPt?.node_id || paras[0]?.id || firstSeedId)
          const para = paras.find((entry) => String(entry.id) === blockId) || paras[0] || null
          const blockText = para ? nextDocText.slice(para.start, para.end) : nextDocText
          const quoteModality = (isPaste || insertedStr.length > 0)
            && (isMarkdownBlockquoteText(insertedStr) || isMarkdownBlockquoteText(blockText))
            ? 'quoted_source'
            : null
          const modality = quoteModality || domModality || (isCompose ? 'dictation' : undefined)
          bridge.recordEdit({
            blockId,
            inserted: insertedStr,
            deleted: deletedStr,
            blockText,
            hwTsUs,
            modality,
            signals: {
              enter: insertedStr.includes('\n'),
              undo: isUndo,
              redo: isRedo,
              ai_resolution: false,
            },
          })
        })
      } catch {
        // Never allow L1 telemetry capture to disrupt live prose editing.
      }
      if (typeof callbacks.onDocChange === 'function') {
        callbacks.onDocChange(nextDocText)
      }
    }),
  ]

  const view = new EditorView({
    state: EditorState.create({ extensions }),
    parent,
  })
  const editor = attachStetEditor(docRef, view)

  if (hydratedFromAutomerge) {
    // Reconcile any out-of-band text changes made while the editor was closed without discarding CRDT history.
    if (typeof initialText === 'string' && editor.view.state.doc.toString() !== initialText) {
      const curText = editor.view.state.doc.toString()
      const diff = computeSurrogateSafeRange(curText, initialText)
      editor.view.dispatch({
        changes: {
          from: diff.from,
          to: diff.to,
          insert: diff.insert,
        },
      })
    }
    pendingSeedIds.length = 0
  } else if (typeof initialText === 'string' && initialText !== '') {
    view.dispatch({ changes: { from: 0, insert: initialText }, userEvent: 'input.type' })
  }
  booting = false

  const attachment = attachTraceToStetEditor(editor, {
    docId,
    sink: (batch) => bridge.accept(batch),
    flushIntervalUs: 1_000_000,
    captureClipboardText: false,
  })

  const applyFormat = (kind) => applyV8MarkdownFormat(editor.view, kind)
  activeComposer = { editor, attachment, bridge, docId, applyFormat }

  let disposed = false
  return {
    editor,
    attachment,
    bridge,
    applyFormat,
    isTypingBurstActive() {
      return bridge.isBurstActive()
    },
    getText() {
      return editor.view.state.doc.toString()
    },
    getBlocks() {
      return extractV8EditorBlocks(editor, firstSeedId)
    },
    getBlockMoves() {
      return extractV8BlockMoves(editor)
    },
    wasHydratedFromAutomerge() {
      return hydratedFromAutomerge
    },
    getGhostHistory() {
      try {
        if (!editor.doc) return { frames: [], deletedPassages: [] }
        return {
          frames: readDocHistoryFrames(editor.doc, 64),
          deletedPassages: readDeletedAnchorPassages(editor.doc, 24),
        }
      } catch {
        return { frames: [], deletedPassages: [] }
      }
    },
    resurrectPassage(rawText, mode = 'cursor') {
      const passage = String(rawText ?? '').trim()
      if (!passage && mode !== 'replace_all') return false
      const state = editor.view.state
      const docLen = state.doc.length
      if (mode === 'replace_all') {
        const target = String(rawText ?? '')
        if (state.doc.toString() === target) return false
        editor.view.dispatch({
          changes: { from: 0, to: docLen, insert: target },
          selection: { anchor: Math.min(target.length, state.selection.main.head) },
          scrollIntoView: true,
          userEvent: 'input.type',
        })
        try { editor.view.focus() } catch { /* ignore */ }
        return true
      }
      if (mode === 'append' || docLen === 0) {
        const sep = docLen === 0
          ? ''
          : state.doc.sliceString(Math.max(0, docLen - 2), docLen) === '\n\n'
            ? ''
            : state.doc.sliceString(Math.max(0, docLen - 1), docLen) === '\n'
              ? '\n'
              : '\n\n'
        const insert = `${sep}${passage}`
        const nextAnchor = docLen + insert.length
        editor.view.dispatch({
          changes: { from: docLen, to: docLen, insert },
          selection: { anchor: nextAnchor, head: nextAnchor },
          scrollIntoView: true,
          userEvent: 'input.type',
        })
        try { editor.view.focus() } catch { /* ignore */ }
        return true
      }
      const sel = state.selection.main
      const from = sel.from
      const to = sel.to
      const before = from > 0 ? state.doc.sliceString(Math.max(0, from - 2), from) : ''
      const needsLeadBreak = from > 0 && from === docLen && !before.endsWith('\n')
      const insert = needsLeadBreak ? `\n\n${passage}` : passage
      editor.view.dispatch({
        changes: { from, to, insert },
        selection: { anchor: from + insert.length, head: from + insert.length },
        scrollIntoView: true,
        userEvent: 'input.type',
      })
      try { editor.view.focus() } catch { /* ignore */ }
      return true
    },
    getAutomergeSnapshot() {
      try {
        const currentDoc = editor.doc
        if (!currentDoc) return null
        const rawBytes = saveDoc(currentDoc)
        const automergeDocBase64 = uint8ArrayToBase64(rawBytes)
        const heads = getDocHeads(currentDoc)
          .filter((h) => typeof h === 'string' && /^[0-9a-f]{64}$/i.test(h))
          .map((h) => h.toLowerCase())
          .sort()
        return {
          automergeDocBase64: automergeDocBase64 || null,
          heads,
          headHash: heads.length === 1 ? heads[0] : null,
        }
      } catch {
        return null
      }
    },
    getSelectionContext() {
      const state = editor.view.state
      const fullText = state.doc.toString()
      const sel = state.selection.main
      const paras = editor.paragraphs()
      const fallbackId = String(paras[0]?.id || firstSeedId)

      if (sel.from !== sel.to) {
        const pt = editor.anchorPointAt(sel.from) || editor.anchorPointAt(sel.to)
        const blockId = pt?.node_id ? String(pt.node_id) : fallbackId
        const para = paras.find((entry) => String(entry.id) === blockId)
        return {
          hasSelection: true,
          selectedText: fullText.slice(sel.from, sel.to),
          fullText,
          blockId,
          blockContent: para ? fullText.slice(para.start, para.end) : fullText.slice(sel.from, sel.to),
        }
      }

      const pt = editor.anchorPointAt(sel.head)
      const ptId = pt?.node_id ? String(pt.node_id) : null
      const para = (ptId && paras.find((entry) => String(entry.id) === ptId)) || paras[0] || null
      const blockContent = para ? fullText.slice(para.start, para.end) : fullText
      return {
        hasSelection: false,
        selectedText: blockContent,
        fullText,
        blockId: para ? String(para.id) : fallbackId,
        blockContent,
      }
    },
    replaceBlock(targetBlockId, nextText) {
      const paras = editor.paragraphs()
      const targetKey = String(targetBlockId ?? '')
      const match = paras.find((entry) => String(entry.id) === targetKey)
        || (paras.length === 1 ? paras[0] : null)
      if (!match) return false
      applyingExternal = true
      try {
        editor.view.dispatch({
          changes: { from: match.start, to: match.end, insert: String(nextText ?? '') },
        })
      } finally {
        applyingExternal = false
      }
      return true
    },
    replaceAll(nextText) {
      editor.view.dispatch({
        changes: { from: 0, to: editor.view.state.doc.length, insert: String(nextText ?? '') },
        userEvent: 'input.type',
      })
    },
    applyExternalText(nextText, nextBlocks = []) {
      const normalized = String(nextText ?? '')
      const current = editor.view.state.doc.toString()
      if (current === normalized) return false
      applyingExternal = true
      try {
        if (Array.isArray(nextBlocks) && nextBlocks.length > 0) {
          const paras = editor.paragraphs()
          if (
            paras.length === nextBlocks.length
            && paras.every((p, idx) => String(p.id) === String(nextBlocks[idx]?.block_id))
          ) {
            const blockChanges = []
            for (let i = 0; i < paras.length; i += 1) {
              const existingSlice = current.slice(paras[i].start, paras[i].end)
              const targetSlice = String(nextBlocks[i]?.content ?? '')
              if (existingSlice !== targetSlice) {
                blockChanges.push({
                  from: paras[i].start,
                  to: paras[i].end,
                  insert: targetSlice,
                })
              }
            }
            if (blockChanges.length > 0) {
              editor.view.dispatch({ changes: blockChanges })
            }
          }
        }

        const afterBlockSync = editor.view.state.doc.toString()
        if (afterBlockSync !== normalized) {
          if (Array.isArray(nextBlocks) && nextBlocks.length > 0) {
            const existingIds = new Set(editor.paragraphs().map((entry) => String(entry.id)))
            pendingSeedIds.length = 0
            for (const block of nextBlocks) {
              const id = typeof block === 'string' ? block : block?.block_id
              if (typeof id === 'string' && id && !existingIds.has(id)) {
                pendingSeedIds.push(id)
              }
            }
          }
          const diff = computeSurrogateSafeRange(afterBlockSync, normalized)
          editor.view.dispatch({
            changes: {
              from: diff.from,
              to: diff.to,
              insert: diff.insert,
            },
          })
        }
      } finally {
        applyingExternal = false
        pendingSeedIds.length = 0
      }
      return true
    },
    applyExternalFileDiff(nextText, nextBlocks = []) {
      const normalized = String(nextText ?? '')
      const before = editor.view.state.doc.toString()
      if (before === normalized) return false
      const diff = computeSurrogateSafeRange(before, normalized)
      const deleted = diff.deleted
      const inserted = diff.insert
      const changed = this.applyExternalText(normalized, nextBlocks)
      if (!changed) return false
      const paras = editor.paragraphs() || []
      const pt = editor.anchorPointAt(diff.from) || editor.anchorPointAt(Math.max(0, diff.from - 1))
      const blockId = String(pt?.node_id || paras[0]?.id || firstSeedId)
      const para = paras.find((entry) => String(entry.id) === blockId) || paras[0] || null
      const blockText = para ? normalized.slice(para.start, para.end) : normalized
      bridge.recordEdit({
        blockId,
        inserted,
        deleted,
        blockText,
        modality: 'external_file_diff',
        signals: {
          enter: inserted.includes('\n'),
          undo: false,
          redo: false,
          ai_resolution: false,
        },
      })
      bridge.flushPendingEdits('manual', true, 'external_file_diff')
      if (typeof callbacks.onDocChange === 'function') callbacks.onDocChange(normalized)
      return true
    },
    setCallbacks(next = {}) {
      if ('onDocChange' in next) {
        callbacks.onDocChange = typeof next.onDocChange === 'function' ? next.onDocChange : null
      }
      if ('onSaveShortcut' in next) {
        callbacks.onSaveShortcut = typeof next.onSaveShortcut === 'function' ? next.onSaveShortcut : null
      }
      if ('onPulseStats' in next) {
        callbacks.onPulseStats = typeof next.onPulseStats === 'function' ? next.onPulseStats : null
        bridge.setStatsListener(callbacks.onPulseStats)
      }
      if ('onBurstActivityChange' in next) {
        callbacks.onBurstActivityChange = typeof next.onBurstActivityChange === 'function' ? next.onBurstActivityChange : null
        bridge.setBurstListener(callbacks.onBurstActivityChange)
      }
      if ('onSelectionChange' in next) {
        callbacks.onSelectionChange = typeof next.onSelectionChange === 'function' ? next.onSelectionChange : null
      }
    },
    attachTo(nextParent) {
      if (disposed || !nextParent || !editor?.view?.dom) return false
      if (editor.view.dom.parentNode !== nextParent && typeof nextParent.appendChild === 'function') {
        nextParent.appendChild(editor.view.dom)
      }
      try { editor.view.requestMeasure?.() } catch { /* ignore */ }
      return true
    },
    detach() {
      if (disposed || !editor?.view?.dom) return false
      try { bridge.flushPendingEdits('detach', false) } catch { /* ignore */ }
      if (editor.view.dom.parentNode && typeof editor.view.dom.remove === 'function') {
        editor.view.dom.remove()
      }
      return true
    },
    async flushPulse() {
      try { attachment.session.flush('manual') } catch { /* ignore */ }
      try { bridge.flushPendingEdits('manual', true) } catch { /* ignore */ }
      return bridge.drain()
    },
    focus() {
      try { editor.view.focus() } catch { /* ignore */ }
    },
    dispose() {
      if (disposed) return
      disposed = true
      try { bridge.flushPendingEdits('detach', true) } catch { /* ignore */ }
      try { attachment.detach() } catch { /* ignore */ }
      try { editor.dispose() } catch { /* ignore */ }
      try { void bridge.drain() } catch { /* ignore */ }
      try { bridge.dispose() } catch { /* ignore */ }
      if (activeComposer && activeComposer.editor === editor) activeComposer = null
    },
  }
}
