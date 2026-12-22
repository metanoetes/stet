// The WP3 live composer: a real CodeMirror 6 view bound to an Automerge post document through the
// WP1 primitives, with the @stet/pulse sensor attached only while this composer is mounted.
//
// Only one composer target may be active in the page. Everything here is created in the mount effect
// and torn down in its cleanup: EditorState/View, the Automerge session, the pulse attachment
// (listeners + timers), and the request outbox. Nothing is global except the test-only debug handle.

import { Compartment, EditorState } from '@codemirror/state'
import { EditorView, keymap, placeholder } from '@codemirror/view'
import { defaultKeymap, history, historyKeymap } from '@codemirror/commands'
import { markdown } from '@codemirror/lang-markdown'
import {
  attachStetEditor,
  ensureReady,
  initDoc,
  mintNodeId,
  stetExtensions,
} from '@stet/pulse/codemirror'
import { attachPulseToStetEditor } from '@stet/pulse/stet-codemirror-pulse'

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

          const attachment = attachPulseToStetEditor(editor, {
            docId: pulseDocId,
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
            ? 'Pulse ready \u00b7 live CodeMirror + Automerge \u00b7 only this composer records keystrokes'
            : 'Pulse live \u00b7 ' + pulseInfo.events + ' ' + (pulseInfo.events === 1 ? 'event' : 'events') +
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
 * Outbox for v8 `@stet/pulse` batches -> `callFieldHost('ingest_v8_pulse', { batch })`.
 */
export function createV8PulseBridge(callFieldHost, docId) {
  const queue = []
  let draining = null
  let retryTimer = null
  let disposed = false
  let onStats = null
  const stats = {
    batches: 0,
    events: 0,
    sent: 0,
    pending: 0,
    acceptedEvents: 0,
    burstCount: 0,
    traceSummary: null,
    error: null,
  }

  const snapshot = () => ({ ...stats })
  const notify = () => {
    if (typeof onStats === 'function') {
      try { onStats(snapshot()) } catch { /* ignore listener failure */ }
    }
  }

  function scheduleRetry() {
    if (disposed || retryTimer !== null) return
    retryTimer = setTimeout(() => {
      retryTimer = null
      void drain()
    }, RETRY_DELAY_MS)
  }

  function accept(batch) {
    if (disposed || !docId) return false
    const normalized = {
      ...batch,
      doc_id: docId,
      events: (batch.events || []).map((event) => ({
        ...event,
        doc_id: docId,
      })),
      dropped: (batch.dropped || []).map((range) => ({ ...range })),
    }
    queue.push(normalized)
    stats.batches += 1
    stats.events += normalized.events.length
    stats.pending = queue.length
    notify()
    Promise.resolve().then(() => { void drain() })
    return true
  }

  function drain() {
    if (draining) return draining
    draining = (async () => {
      try {
        while (queue.length > 0) {
          if (disposed) return false
          const batch = queue[0]
          try {
            const res = await callFieldHost('ingest_v8_pulse', { batch })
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
    drain,
    snapshot,
    setStatsListener(fn) { onStats = fn },
    dispose() {
      disposed = true
      if (retryTimer !== null) {
        clearTimeout(retryTimer)
        retryTimer = null
      }
    },
  }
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

/**
 * Mount the single active CodeMirror 6 + Automerge 3.5.0 + `@stet/pulse` instance for a v8 Essay.
 */
export async function mountV8EssayEditor({
  parent,
  docId,
  initialText = '',
  anchorIds = [],
  callFieldHost,
  onDocChange,
  onSaveShortcut,
  onPulseStats,
  placeholderText = 'Write your essay in Markdown…',
}) {
  await ensureReady()
  const seededIds = Array.isArray(anchorIds) ? anchorIds.filter((id) => typeof id === 'string' && id) : []
  let mintIndex = 0
  const mint = () => {
    const seeded = seededIds[mintIndex]
    mintIndex += 1
    return seeded || mintNodeId()
  }

  const docRef = { doc: initDoc(docId) }
  const bridge = createV8PulseBridge(callFieldHost, docId)
  if (typeof onPulseStats === 'function') bridge.setStatsListener(onPulseStats)

  let booting = true
  const extensions = [
    stetExtensions({ mint }),
    history(),
    markdown(),
    keymap.of([
      {
        key: 'Mod-s',
        run: () => {
          if (typeof onSaveShortcut === 'function') onSaveShortcut()
          return true
        },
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
      if (booting || !update.docChanged) return
      if (typeof onDocChange === 'function') {
        onDocChange(update.state.doc.toString())
      }
    }),
  ]

  const view = new EditorView({
    state: EditorState.create({ extensions }),
    parent,
  })
  const editor = attachStetEditor(docRef, view)

  if (typeof initialText === 'string' && initialText !== '') {
    view.dispatch({ changes: { from: 0, insert: initialText }, userEvent: 'input.type' })
  }
  booting = false

  const attachment = attachPulseToStetEditor(editor, {
    docId,
    sink: (batch) => bridge.accept(batch),
    flushIntervalUs: 1_000_000,
    captureClipboardText: false,
  })

  activeComposer = { editor, attachment, bridge, docId }

  let disposed = false
  return {
    editor,
    attachment,
    bridge,
    getText() {
      return editor.view.state.doc.toString()
    },
    getBlocks() {
      return extractV8EditorBlocks(editor, seededIds[0] || 'b_0')
    },
    getSelectionContext() {
      const state = editor.view.state
      const fullText = state.doc.toString()
      const sel = state.selection.main
      const paras = editor.paragraphs()
      const fallbackId = String(paras[0]?.id || seededIds[0] || 'b_0')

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
      editor.view.dispatch({
        changes: { from: match.start, to: match.end, insert: String(nextText ?? '') },
        userEvent: 'input.type',
      })
      return true
    },
    replaceAll(nextText) {
      editor.view.dispatch({
        changes: { from: 0, to: editor.view.state.doc.length, insert: String(nextText ?? '') },
        userEvent: 'input.type',
      })
    },
    async flushPulse() {
      try { attachment.session.flush('manual') } catch { /* ignore */ }
      return bridge.drain()
    },
    focus() {
      try { editor.view.focus() } catch { /* ignore */ }
    },
    dispose() {
      if (disposed) return
      disposed = true
      try { attachment.detach() } catch { /* ignore */ }
      try { editor.dispose() } catch { /* ignore */ }
      try { void bridge.drain() } catch { /* ignore */ }
      try { bridge.dispose() } catch { /* ignore */ }
      if (activeComposer && activeComposer.editor === editor) activeComposer = null
    },
  }
}
