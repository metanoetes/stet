// Step 2B: the DSH turn import hook (`host/dsh-import.js`) and its wiring in `index.js`.
//
// The extractors are pure, so these tests drive them with plain fake Session/event objects shaped
// like DSH's documented log (`type`, `seq`, `time`, `data`). The hook tests use a fake `hostCall`
// and assert the exact `importDshTurn` params, per-session serialization, error containment and
// teardown. The last test runs the real plugin `apply` end to end against the real sidecar binary.

import assert from 'node:assert/strict'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'

import * as plugin from '../index.js'
import {
  DSH_EXTRACTOR_VERSION,
  createDshImportHook,
  extractPrompt,
  extractResponse,
  extractTurnImport,
  findTurnBracket,
  joinParagraphs,
  readTurnEvents,
  registerDshImportHook,
  sessionSkipReason,
  textBlocks,
} from '../host/dsh-import.js'
import { STET_METHODS } from '../host/route.js'

/** The exact param keys the Host-only `importDshTurn` RPC accepts. */
const PARAM_KEYS = [
  'session_id', 'turn', 'prompt_text', 'response_text', 'started_at_ms', 'ended_at_ms', 'outcome',
  'prompt_event_seqs', 'response_event_seqs', 'prompt_message_ids', 'response_message_ids',
  'provider', 'model', 'parent_session_id', 'extractor_version',
]

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
const quietLogger = () => ({ info() {}, debug() {}, warn() {}, error() {} })

/* ------------------------------------------------------------------ fakes */

const text = (...parts) => parts.map((part) => ({ type: 'text', text: part }))
const reasoning = (value) => ({ type: 'reasoning', text: value })

/** A log builder: `seq` is the event's index and `time` advances 10ms per event, as in a real log. */
function logBuilder() {
  const events = []
  let clock = 1_700_000_000_000
  const push = (type, data) => {
    clock += 10
    const event = { type, seq: events.length, time: clock, data }
    events.push(event)
    return event
  }
  return {
    events,
    push,
    turnStart: (turn) => push('turn/start', { turn }),
    turnEnd: (turn, kind = 'completed') => push('turn/end', { turn, reason: { kind } }),
    stepStart: (turn, step) => push('step/start', { turn, step }),
    stepEnd: (turn, step) => push('step/end', { turn, step }),
    // `user/message` data IS the UserMessage (`{ role, id, content, source }`): no `message`
    // wrapper and no turn/step fields, unlike `assistant/message` below.
    user: (_turn, content, source = { kind: 'user' }, id = `m_u_${events.length}`) =>
      push('user/message', { role: 'user', id, content, source }),
    injected: (_turn, content, kind = 'agent-instructions') =>
      push('user/message', { role: 'user', id: `m_i_${events.length}`, content, source: { kind } }),
    assistant: (turn, step, content, source = { kind: 'model', provider: 'deepseek', model: 'glm-5.4' }, id = `m_a_${events.length}`) =>
      push('assistant/message', { turn, step, message: { id, role: 'assistant', content, source }, stream: [] }),
    attempt: (turn, step) => push('assistant/attempt', { turn, step, stream: [] }),
    tool: (turn, step, callId, name) => {
      push('tool/call', { turn, step, callId, name, arguments: '{}' })
      push('tool/result', {
        turn, step,
        message: { id: `m_t_${events.length}`, role: 'tool', content: text('ok'), source: { kind: 'tool', callId }, toolCallId: callId },
      })
    },
    system: (turn, step) =>
      push('system/message', { turn, step, message: { id: 'm_s', role: 'system', content: text('You are…'), source: { kind: 'system-prompt' } } }),
  }
}

/** A Session-shaped fake exposing only the documented read surface; every read is recorded. */
function fakeSession({ id = 'sess_1', events = [], header = {}, inheritedEventCount = 0 } = {}) {
  const reads = []
  return {
    id,
    header,
    inheritedEventCount,
    reads,
    async readEvents(from, to) {
      reads.push([from, to])
      return events.slice(from, to)
    },
  }
}

/* ---------------------------------------------------------- pure extractors */

test('textBlocks keeps non-blank text blocks only; joinParagraphs separates parts with a blank line', () => {
  const content = [
    { type: 'text', text: ' First. ' },
    { type: 'reasoning', text: 'hidden' },
    { type: 'text', text: '   ' },
    { type: 'tool-call', id: 'c', name: 'n', arguments: '{}' },
    { type: 'text', text: 'Second.' },
    null,
    'text',
  ]
  assert.deepEqual(textBlocks(content), ['First.', 'Second.'])
  assert.deepEqual(textBlocks(undefined), [])
  assert.equal(joinParagraphs(['a', '', '  ', 'b']), 'a\n\nb')
  assert.equal(joinParagraphs([]), '')
})

test('extractPrompt ignores user/message events with null or non-object data without throwing', () => {
  const out = extractPrompt([
    { type: 'user/message', seq: 1, data: null },
    { type: 'user/message', seq: 2, data: undefined },
    { type: 'user/message', seq: 3, data: 'corrupted' },
    { type: 'user/message', seq: 4, data: { role: 'user', id: 'u4', content: text('Valid prompt'), source: { kind: 'user' } } },
  ])
  assert.equal(out.text, 'Valid prompt')
  assert.deepEqual(out.eventSeqs, [4])
  assert.deepEqual(out.messageIds, ['u4'])
})

test('extractPrompt concatenates human text across blocks and mid-turn messages and excludes injected user messages', () => {
  const b = logBuilder()
  b.turnStart(3)
  b.user(3, text('First ', 'paragraph.')) // seq 1
  b.injected(3, text('AGENTS.md says…'), 'agent-instructions') // seq 2: runtime context
  b.assistant(3, 0, text('Working.'))
  b.user(3, text('Steer: actually do X')) // seq 4: mid-turn steering
  b.injected(3, text('<skill>…</skill>'), 'skill') // seq 5: skill content
  b.user(3, [{ type: 'image', attachment: {} }]) // seq 6: human, image-only
  b.turnEnd(3)

  const prompt = extractPrompt(b.events)
  assert.equal(prompt.text, 'First\n\nparagraph.\n\nSteer: actually do X')
  assert.deepEqual(prompt.eventSeqs, [1, 4, 6], 'every human message is recorded, text or not')
  assert.deepEqual(prompt.messageIds, ['m_u_1', 'm_u_4', 'm_u_6'])

  assert.deepEqual(extractPrompt([]), { text: '', eventSeqs: [], messageIds: [] })
})

test('regression: a user/message from a real DSH log carries the UserMessage as its data, with no message wrapper', () => {
  // Envelope copied from a real session log (dsh-session: `'user/message': UserMessage`):
  // {"type":"user/message","seq":8,"data":{"role":"user","id":"…","content":[…],"source":{"kind":"user",…}}}
  const events = [
    { type: 'turn/start', seq: 7, time: 1_700_000_000_000, data: { turn: 4 } },
    {
      type: 'user/message', seq: 8, time: 1_700_000_000_010,
      data: {
        role: 'user', id: 'msg_01REALUSER',
        content: [{ type: 'text', text: 'What is grace?' }, { type: 'text', text: 'And mercy?' }],
        source: { kind: 'user' },
      },
    },
    {
      type: 'assistant/message', seq: 9, time: 1_700_000_000_020,
      data: {
        turn: 4, step: 0,
        message: {
          id: 'msg_01REALMODEL', role: 'assistant',
          content: [{ type: 'text', text: 'Grace is unearned.' }],
          source: { kind: 'model', provider: 'deepseek', model: 'glm-5.4' },
        },
        stream: [],
      },
    },
    { type: 'turn/end', seq: 10, time: 1_700_000_000_030, data: { turn: 4, reason: { kind: 'completed' } } },
  ]

  const prompt = extractPrompt(events)
  assert.equal(prompt.text, 'What is grace?\n\nAnd mercy?', 'the real envelope yields the prompt')
  assert.deepEqual(prompt.eventSeqs, [8])
  assert.deepEqual(prompt.messageIds, ['msg_01REALUSER'])

  const { params } = extractTurnImport({ id: 'sess_real', header: {} }, findTurnBracket(events, events[3]))
  assert.equal(params.prompt_text, 'What is grace?\n\nAnd mercy?')
  assert.equal(params.response_text, 'Grace is unearned.')
  assert.deepEqual(params.prompt_event_seqs, [8])
  assert.deepEqual(params.response_event_seqs, [9])
  assert.deepEqual(params.prompt_message_ids, ['msg_01REALUSER'])
  assert.deepEqual(params.response_message_ids, ['msg_01REALMODEL'])
  assert.equal(params.turn, 4)

  // The wrapper shape belongs to assistant/message only; a user/message in that shape has no
  // `data.source` and is not a human prompt. This pins the real contract so the extractor cannot
  // silently drift back to reading `data.message`.
  const wrapped = [{ ...events[1], data: { message: events[1].data } }]
  assert.deepEqual(extractPrompt(wrapped), { text: '', eventSeqs: [], messageIds: [] })
})

test('extractResponse concatenates visible assistant text across tool-loop steps and keeps the last provider/model', () => {
  const b = logBuilder()
  b.turnStart(0) // seq 0
  b.user(0, text('Question?')) // seq 1
  b.system(0, 0) // seq 2
  b.assistant(0, 0, [reasoning('thinking…'), ...text('Let me check.')]) // seq 3
  b.tool(0, 0, 'c1', 'bash') // seq 4, 5
  b.assistant(0, 0, []) // seq 6: empty → not part of the response
  b.attempt(0, 1) // seq 7: never part of the response
  b.assistant(0, 1, text('Result:', '', 'done'), { kind: 'model', provider: 'openai', model: 'gpt-x' }) // seq 8
  b.stepEnd(0, 1) // seq 9
  b.turnEnd(0) // seq 10

  const response = extractResponse(b.events)
  assert.equal(response.text, 'Let me check.\n\nResult:\n\ndone')
  assert.deepEqual(response.eventSeqs, [3, 8])
  assert.deepEqual(response.messageIds, ['m_a_3', 'm_a_8'])
  assert.equal(response.provider, 'openai')
  assert.equal(response.model, 'gpt-x')

  const none = extractResponse([b.events[1], b.events[2], b.events[4], b.events[5], b.events[6], b.events[7]])
  assert.deepEqual(none, { text: '', eventSeqs: [], messageIds: [], provider: null, model: null })
})

test('findTurnBracket brackets exactly the matching turn: the last turn/start with that number through its end', () => {
  const b = logBuilder()
  b.turnStart(0); b.user(0, text('q0')); b.assistant(0, 0, text('a0')); b.turnEnd(0) // seqs 0-3
  b.push('hook/invoked', { x: 1 }) // seq 4: a log-only event between turns
  b.turnStart(1); b.user(1, text('q1')); b.assistant(1, 0, text('a1')); b.turnEnd(1) // seqs 5-8
  b.turnStart(2); b.user(2, text('q2')); b.turnEnd(2, 'aborted') // seqs 9-11

  const end1 = b.events[8]
  const bracket = findTurnBracket(b.events, end1)
  assert.equal(bracket.start, b.events[5])
  assert.equal(bracket.end, end1)
  assert.deepEqual(bracket.events.map((event) => event.seq), [5, 6, 7, 8], 'turn 0 and the inter-turn event stay out')

  assert.equal(findTurnBracket(b.events.slice(6), end1), null, 'a slice without the start is not a bracket')
  assert.equal(findTurnBracket(b.events.slice(0, 8), end1), null, 'a slice without the end is not a bracket')
  assert.equal(findTurnBracket(b.events, b.events[7]), null, 'only a turn/end can be bracketed')
  assert.equal(findTurnBracket(b.events, { type: 'turn/end', seq: 999, data: { turn: 1 } }), null)
})

test('extractTurnImport builds the importDshTurn params from one bracket', () => {
  const b = logBuilder()
  b.turnStart(7) // seq 0
  b.user(7, text('What is grace?')) // seq 1
  b.assistant(7, 0, text('Grace is unearned.', '', 'It precedes merit.')) // seq 2
  b.turnEnd(7, 'max-tokens') // seq 3
  const session = fakeSession({
    id: 'sess_42', events: b.events, header: { parentSession: 'sess_parent', origin: 'rewind' },
  })
  const { params } = extractTurnImport(session, findTurnBracket(b.events, b.events[3]))

  assert.deepEqual(Object.keys(params).sort(), [...PARAM_KEYS].sort(), 'exactly the RPC params, no DSH internals')
  assert.deepEqual(params, {
    session_id: 'sess_42',
    turn: 7,
    prompt_text: 'What is grace?',
    response_text: 'Grace is unearned.\n\nIt precedes merit.',
    started_at_ms: b.events[0].time,
    ended_at_ms: b.events[3].time,
    outcome: 'max-tokens',
    prompt_event_seqs: [1],
    response_event_seqs: [2],
    prompt_message_ids: ['m_u_1'],
    response_message_ids: ['m_a_2'],
    provider: 'deepseek',
    model: 'glm-5.4',
    parent_session_id: 'sess_parent',
    extractor_version: 'dsh-turn-v1',
  })
  assert.equal(DSH_EXTRACTOR_VERSION, 'dsh-turn-v1')
  // Without lineage the parent is null, never an empty string.
  const plain = extractTurnImport({ id: 's', header: {} }, findTurnBracket(b.events, b.events[3]))
  assert.equal(plain.params.parent_session_id, null)
})

test('extractTurnImport skips a turn with no human prompt or no visible response text', () => {
  let b = logBuilder()
  b.turnStart(0)
  b.injected(0, text('context only'), 'agent-instructions')
  b.assistant(0, 0, text('answer'))
  b.turnEnd(0)
  let bracket = findTurnBracket(b.events, b.events[3])
  assert.match(extractTurnImport({ id: 's', header: {} }, bracket).skip, /no human prompt text/)

  b = logBuilder()
  b.turnStart(0)
  b.user(0, text('q'))
  b.assistant(0, 0, [reasoning('…')])
  b.attempt(0, 1)
  b.tool(0, 1, 'c', 'bash')
  b.turnEnd(0, 'error')
  bracket = findTurnBracket(b.events, b.events.at(-1))
  assert.match(extractTurnImport({ id: 's', header: {} }, bracket).skip, /no visible assistant text/)

  // An end timestamp before the start (a clock adjustment between appends) is clamped, not lost.
  b = logBuilder()
  b.turnStart(0)
  b.user(0, text('q'))
  b.assistant(0, 0, text('a'))
  const end = b.turnEnd(0)
  end.time = b.events[0].time - 5
  bracket = findTurnBracket(b.events, end)
  const { params } = extractTurnImport({ id: 's', header: {} }, bracket)
  assert.equal(params.ended_at_ms, params.started_at_ms)

  assert.equal(extractTurnImport({ id: '  ', header: {} }, bracket).skip, 'session has no id')
  assert.equal(extractTurnImport({ id: 's', header: {} }, null).skip, 'no turn bracket')
  end.data = { turn: 0 }
  assert.equal(
    extractTurnImport({ id: 's', header: {} }, findTurnBracket(b.events, end)).skip,
    'turn/end carries no reason kind',
  )
})

test('subagent children are skipped; ordinary, side and rewind sessions are imported', () => {
  assert.equal(sessionSkipReason({ header: {} }), null)
  assert.equal(sessionSkipReason({ header: { origin: 'side', parentSession: 'p' } }), null)
  assert.equal(sessionSkipReason({ header: { origin: 'rewind', parentSession: 'p' } }), null)
  assert.equal(sessionSkipReason({ header: { delegationDepth: 0 } }), null)
  assert.equal(sessionSkipReason({}), null)
  assert.equal(sessionSkipReason(null), null)
  assert.match(sessionSkipReason({ header: { origin: 'subagent', delegationDepth: 1 } }), /origin is 'subagent'/)
  assert.match(sessionSkipReason({ header: { delegationDepth: 2 } }), /delegation depth is 2/)
})

/* ------------------------------------------------------------- event reading */

test('readTurnEvents reads only the own range and grows a backward window until the turn/start is found', async () => {
  const b = logBuilder()
  b.turnStart(0); b.user(0, text('q')); b.assistant(0, 0, text('a')); b.turnEnd(0) // seqs 0-3
  b.turnStart(1) // seq 4
  b.user(1, text('long'))
  for (let index = 0; index < 300; index += 1) b.tool(1, 1, `c${index}`, 'bash') // 600 events
  b.assistant(1, 1, text('done'))
  const end = b.turnEnd(1) // seq 607

  const session = fakeSession({ events: b.events })
  const bracket = await readTurnEvents(session, end, { window: 128 })
  assert.equal(bracket.start, b.events[4], "turn 1's own start, never turn 0's")
  assert.equal(bracket.end, end)
  assert.equal(bracket.events.length, 604)
  assert.equal(session.reads.length, 4, 'the window doubled 128 → 256 → 512 → 1024: ' + JSON.stringify(session.reads))
  for (const [from, to] of session.reads) {
    assert.equal(to, end.seq + 1, 'the read is half-open through the end event')
    assert.ok(from >= 0, 'never below the log start')
  }
  assert.deepEqual(session.reads[0], [end.seq + 1 - 128, end.seq + 1])

  // A short turn is one read.
  const short = fakeSession({ events: b.events })
  const shortBracket = await readTurnEvents(short, b.events[3])
  assert.equal(shortBracket.start, b.events[0])
  assert.equal(short.reads.length, 1)

  // A fork whose inherited prefix ends inside a turn: the start lies before inheritedEventCount
  // and must not be used, so the turn is skipped instead of re-imported from the parent's events.
  const seeded = fakeSession({ events: b.events, inheritedEventCount: 3 })
  const result = await readTurnEvents(seeded, b.events[3], { window: 4096 })
  assert.match(result.skip, /no turn\/start for turn 0 in the session's own events/)
  assert.deepEqual(seeded.reads, [[3, 4]], 'the read is clamped to inheritedEventCount')

  // An inherited turn/end itself never triggers a read.
  const inside = fakeSession({ events: b.events, inheritedEventCount: 4 })
  assert.match((await readTurnEvents(inside, b.events[3])).skip, /lies in the inherited prefix/)
  assert.deepEqual(inside.reads, [])

  // Degenerate sessions are reported, never thrown.
  assert.match((await readTurnEvents({ id: 's' }, b.events[3])).skip, /cannot read events/)
  assert.match((await readTurnEvents({ id: 's', readEvents() {} }, { type: 'turn/end' })).skip, /no seq/)
  const failing = {
    id: 's', inheritedEventCount: 0,
    async readEvents() { throw new Error('boom'); },
  }
  assert.match((await readTurnEvents(failing, b.events[3])).skip, /readEvents\(0, 4\) failed: boom/)
})

/* --------------------------------------------------------------------- hook */

test('the hook imports a turn/end through hostCall importDshTurn, ignores other events, and logs skips', async () => {
  const calls = []
  const logs = []
  const logger = {
    info: (...args) => logs.push(['info', args[0]]),
    debug: (...args) => logs.push(['debug', args[0]]),
    warn: (...args) => logs.push(['warn', args[0]]),
    error: (...args) => logs.push(['error', args[0]]),
  }
  const hook = createDshImportHook({
    logger,
    hostCall: async (method, params) => {
      calls.push({ method, params })
      return { ok: true, value: { prompt_post_id: 'p_1', already_imported: false } }
    },
  })
  assert.throws(() => createDshImportHook({}), /hostCall/)

  const b = logBuilder()
  b.turnStart(0); b.user(0, text('Hello')); b.assistant(0, 0, text('Hi there.')); b.turnEnd(0)
  const session = fakeSession({ id: 'sess_9', events: b.events, header: { origin: 'side' } })

  hook.listener(session, b.events[1]) // user/message: not a trigger
  hook.listener(session, { type: 'turn/end', seq: 99, time: 1, data: { turn: 5, reason: { kind: 'completed' } } }) // no start
  hook.listener(session, b.events[3]) // the real turn
  hook.listener(null, b.events[3]) // a session-less event is contained
  assert.equal(hook.pending, 2, "the three sess_9 events share one queue; the session-less one gets its own")

  await hook.dispose()
  assert.equal(hook.pending, 0)
  assert.equal(calls.length, 1, 'only the real turn reached the host')
  assert.equal(calls[0].method, 'importDshTurn')
  assert.equal(calls[0].params.session_id, 'sess_9')
  assert.equal(calls[0].params.turn, 0)
  assert.equal(calls[0].params.prompt_text, 'Hello')
  assert.equal(calls[0].params.response_text, 'Hi there.')
  assert.equal(calls[0].params.outcome, 'completed')
  assert.equal(calls[0].params.extractor_version, DSH_EXTRACTOR_VERSION)
  assert.ok(logs.some(([level, line]) => level === 'info' && /no turn\/start for turn 5/.test(line)))
  assert.ok(logs.some(([level, line]) => level === 'info' && /cannot read events/.test(line)))
  assert.ok(logs.some(([level, line]) => level === 'debug' && /imported/.test(line)))

  // After disposal nothing is admitted.
  hook.listener(session, b.events[3])
  assert.equal(hook.pending, 0)
  assert.equal(calls.length, 1)
})

test('a failed hostCall is logged with its code, already_imported is fine, and thrown errors are contained', async () => {
  const b = logBuilder()
  b.turnStart(0); b.user(0, text('q')); b.assistant(0, 0, text('a')); b.turnEnd(0)
  const session = fakeSession({ id: 'sess_e', events: b.events })

  const warns = []
  const failing = createDshImportHook({
    logger: { ...quietLogger(), warn: (...args) => warns.push(args[0]) },
    hostCall: async () => ({ ok: false, error: { code: 'import_conflict', message: 'different text' } }),
  })
  failing.listener(session, b.events[3])
  await failing.dispose()
  assert.equal(warns.length, 1)
  assert.match(warns[0], /sess_e turn 0 failed: import_conflict: different text/)

  const malformed = createDshImportHook({
    logger: { ...quietLogger(), warn: (...args) => warns.push(args[0]) },
    hostCall: async () => null,
  })
  malformed.listener(session, b.events[3])
  await malformed.dispose()
  assert.match(warns[1], /invalid_response/)

  const infos = []
  const repeated = createDshImportHook({
    logger: { ...quietLogger(), info: (...args) => infos.push(args[0]), warn: () => assert.fail('already_imported is not a warning') },
    hostCall: async () => ({ ok: true, value: { already_imported: true } }),
  })
  repeated.listener(session, b.events[3])
  await repeated.dispose()
  assert.ok(infos.some((line) => /already imported/.test(line)))

  const thrown = []
  const throwing = createDshImportHook({
    logger: { ...quietLogger(), warn: (...args) => thrown.push(args) },
    hostCall: async () => { throw new Error('sidecar died'); },
  })
  throwing.listener(session, b.events[3])
  await throwing.dispose()
  assert.equal(thrown.length, 1)
  assert.equal(thrown[0][1].message, 'sidecar died')

  const subCalls = []
  const sub = createDshImportHook({
    logger: quietLogger(),
    hostCall: async (method) => { subCalls.push(method); return { ok: true, value: {} }; },
  })
  sub.listener(fakeSession({ id: 'child', events: b.events, header: { origin: 'subagent', delegationDepth: 1 } }), b.events[3])
  sub.listener(fakeSession({ id: 'deep', events: b.events, header: { delegationDepth: 3 } }), b.events[3])
  await sub.dispose()
  assert.deepEqual(subCalls, [], 'subagent children never reach the host')
})

test('turn/end imports for one session are serialized while different sessions interleave', async () => {
  const order = []
  const gates = []
  const hostCall = (method, params) => new Promise((resolve) => {
    order.push(`${params.session_id} t${params.turn}`)
    gates.push(resolve)
  })
  const hook = createDshImportHook({ logger: quietLogger(), hostCall })
  const b = logBuilder()
  b.turnStart(0); b.user(0, text('q0')); b.assistant(0, 0, text('a0')); b.turnEnd(0) // seqs 0-3
  b.turnStart(1); b.user(1, text('q1')); b.assistant(1, 0, text('a1')); b.turnEnd(1) // seqs 4-7
  const sessionA = fakeSession({ id: 'A', events: b.events })
  const sessionC = fakeSession({ id: 'C', events: b.events })

  hook.listener(sessionA, b.events[3]) // A t0
  hook.listener(sessionA, b.events[7]) // A t1 must wait for A t0
  hook.listener(sessionC, b.events[3]) // C t0 runs concurrently
  await sleep(5)
  assert.deepEqual(order, ['A t0', 'C t0'], "A's second turn waits for its first")
  assert.equal(hook.pending, 2)

  gates[0]({ ok: true, value: {} })
  await sleep(5)
  assert.deepEqual(order, ['A t0', 'C t0', 'A t1'])

  gates[2]({ ok: true, value: {} })
  gates[1]({ ok: true, value: {} })
  await hook.dispose()
  assert.equal(hook.pending, 0)
})

test('registerDshImportHook registers a global session/event listener, honours the config flag, and unregisters cleanly', async () => {
  const registrations = []
  const ctx = {
    on(name, listener, options) {
      const record = { name, listener, options, removed: false }
      registrations.push(record)
      return () => {
        const was = !record.removed
        record.removed = true
        return was
      }
    },
  }
  const hostCall = async () => ({ ok: true, value: {} })

  assert.equal(registerDshImportHook({ get() {} }, { hostCall }), null, 'no event bus → nothing registered')
  assert.equal(registerDshImportHook(ctx, { hostCall, config: { dshImportEnabled: false } }), null, 'config flag off')
  assert.equal(registrations.length, 0)

  const registered = registerDshImportHook(ctx, { hostCall, logger: quietLogger() })
  assert.ok(registered)
  assert.equal(registrations.length, 1)
  assert.equal(registrations[0].name, 'session/event')
  assert.equal(registrations[0].listener, registered.hook.listener)
  assert.deepEqual(registrations[0].options, { global: true }, 'every session reaches the root plugin')

  assert.equal(await registered.unregister(), true)
  assert.equal(registrations[0].removed, true)
  assert.equal(await registered.unregister(), false, 'a second unregister is a harmless no-op')
})

/* ----------------------------------------------------------- plugin wiring */

function fakeResponse() {
  return {
    status: 0,
    headers: {},
    text: '',
    setHeader(name, value) { this.headers[name.toLowerCase()] = value },
    writeHead(status, headers) {
      this.status = status
      this.headers = { ...this.headers, ...headers }
    },
    end(body) { this.text = body ?? '' },
  }
}

async function post(handler, body) {
  const req = {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    async *[Symbol.asyncIterator]() { yield Buffer.from(JSON.stringify(body)) },
  }
  const res = fakeResponse()
  await handler(req, res)
  return JSON.parse(res.text)
}

/** A Host context fake with the optional event bus and a recording effect scope. */
function fakeCtx({ warnings } = {}) {
  const listeners = []
  const effects = []
  const registrations = []
  const webServer = { register(route) { registrations.push(route); return () => {} } }
  const ctx = {
    listeners,
    effects,
    registrations,
    get(name) { return name === 'webServer' ? webServer : undefined },
    on(name, listener, options) {
      const record = { name, listener, options, removed: false }
      listeners.push(record)
      return () => { record.removed = true; return true }
    },
    effect(execute, label) {
      const cleanup = execute()
      effects.push({ cleanup, label })
      return () => cleanup?.()
    },
    logger: { ...quietLogger(), warn: (...args) => warnings.push(args), error: (...args) => warnings.push(args) },
  }
  return ctx
}

test('apply wires the DSH import listener into the route effect unless dshImportEnabled is false', async (t) => {
  const applied = []
  t.after(async () => {
    for (const ctx of applied) {
      await ctx.effects[0].cleanup()
      for (const effect of ctx.effects.slice(1)) await effect.cleanup()
    }
  })
  const enabled = fakeCtx()
  applied.push(enabled)
  plugin.apply(enabled, { vaultPath: join(tmpdir(), 'stet-unused.sqlite'), vaultKeyHex: 'cc'.repeat(32) })
  assert.equal(enabled.listeners.length, 1)
  assert.equal(enabled.listeners[0].name, 'session/event')
  assert.deepEqual(enabled.listeners[0].options, { global: true })
  // This context has no `tools` service, so the effects are the route and the taste loop only.
  assert.equal(enabled.effects.length, 2, 'the listener adds no effect; the route effect owns its teardown')
  assert.equal(enabled.effects[0].label, 'stet: HTTP route')
  assert.equal(typeof enabled.listeners[0].listener, 'function')

  const disabled = fakeCtx()
  applied.push(disabled)
  plugin.apply(disabled, { vaultPath: join(tmpdir(), 'stet-unused.sqlite'), vaultKeyHex: 'cc'.repeat(32), dshImportEnabled: false })
  assert.equal(disabled.listeners.length, 0)
  assert.equal(disabled.effects.length, 2)

  const noBus = fakeCtx()
  applied.push(noBus)
  delete noBus.on
  plugin.apply(noBus, { vaultPath: join(tmpdir(), 'stet-unused.sqlite'), vaultKeyHex: 'cc'.repeat(32) })
  assert.equal(noBus.effects.length, 2, 'a Host without an event bus still loads cleanly')
  assert.equal('inject' in plugin, false)
})

test('importDshTurn stays Host-only: the browser allowlist never names it while the hook uses it', async () => {
  assert.equal(STET_METHODS.includes('importDshTurn'), false)
  const b = logBuilder()
  b.turnStart(0); b.user(0, text('q')); b.assistant(0, 0, text('a')); b.turnEnd(0)
  const seen = []
  const hook = createDshImportHook({
    logger: quietLogger(),
    hostCall: async (method, params) => { seen.push(method); return { ok: true, value: params } },
  })
  hook.listener(fakeSession({ events: b.events }), b.events[3])
  await hook.dispose()
  assert.deepEqual(seen, ['importDshTurn'])
})

test('apply end to end: a turn/end becomes a dsh prompt/response pair through the real sidecar', async (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'stet-dsh-import-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))

  const warnings = []
  const ctx = fakeCtx({ warnings })
  plugin.apply(ctx, {
    vaultPath: join(directory, 'dsh-import.sqlite'),
    vaultKeyHex: 'bb'.repeat(32),
  })
  assert.equal(ctx.listeners.length, 1)

  const b = logBuilder()
  b.turnStart(2)
  b.user(2, text('What is grace?'))
  b.assistant(2, 0, text('Grace is unearned.', '', 'It precedes merit.'))
  b.turnEnd(2)
  const listener = ctx.listeners[0].listener

  // Events that must produce nothing: a subagent child and a non-end event.
  listener(fakeSession({ id: 'child', events: b.events, header: { origin: 'subagent', delegationDepth: 1 } }), b.events[3])
  listener(fakeSession({ id: 'sess_e2e', events: b.events }), b.events[1])
  // The real one.
  listener(fakeSession({ id: 'sess_e2e', events: b.events, header: { parentSession: 'sess_origin' } }), b.events[3])

  const handler = ctx.registrations[0].handler
  const deadline = Date.now() + 15_000
  let posts = []
  while (Date.now() < deadline) {
    const state = await post(handler, { method: 'state', params: {} })
    assert.equal(state.ok, true, 'state works while the import runs: ' + JSON.stringify(state))
    posts = state.value.posts
    if (posts.length >= 2) break
    await sleep(50)
  }
  assert.equal(posts.length, 2, 'exactly one prompt/response pair: ' + JSON.stringify(posts.map((post) => post.role)))
  assert.ok(posts.every((post) => post.board === 'dsh'))
  const prompt = posts.find((post) => post.role === 'dsh_prompt')
  const response = posts.find((post) => post.role === 'dsh_response')
  assert.equal(prompt.source_ref, 'dsh:v1:sess_e2e:t2:prompt')
  assert.equal(response.source_ref, 'dsh:v1:sess_e2e:t2:response')
  const meta = JSON.parse(prompt.source_meta_json)
  assert.equal(meta.outcome, 'completed')
  assert.equal(meta.parent_session_id, 'sess_origin')
  assert.equal(meta.extractor_version, DSH_EXTRACTOR_VERSION)
  assert.equal(warnings.length, 0, 'no warnings: ' + JSON.stringify(warnings))

  // The browser allowlist still refuses the RPC over HTTP while the route is alive.
  const refused = await post(handler, { method: 'importDshTurn', params: {} })
  assert.equal(refused.ok, false)
  assert.equal(refused.error.code, 'unknown_method')

  // Teardown: the listener is removed, the queue drains, then the route (and sidecar) go away.
  await ctx.effects[0].cleanup()
  assert.equal(ctx.listeners[0].removed, true)
  for (const effect of ctx.effects.slice(1)) await effect.cleanup()
})
