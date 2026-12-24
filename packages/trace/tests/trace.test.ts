import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import { TRACE_DEFAULTS, TraceSession } from '../src/trace.ts'
import type { TraceOptions } from '../src/trace.ts'
import type { TraceBatch, TransferPayload } from '../src/types.ts'

const RANGE = {
  anchor: { node_id: 'n_alpha', offset: 3 },
  head: { node_id: 'n_alpha', offset: 3 },
  collapsed: true,
}

function harness(options: Partial<TraceOptions> = {}) {
  const batches: TraceBatch[] = []
  let accept = true
  const session = new TraceSession({
    docId: 'p_test',
    adapter: 'textarea',
    sink: (batch) => {
      if (!accept) return false
      batches.push(batch)
      return true
    },
    getRange: () => RANGE,
    flushIntervalUs: 10_000_000,
    ...options,
  })
  return {
    session,
    batches,
    setAccept(value: boolean) { accept = value },
  }
}

function onlyBatch(batches: TraceBatch[]): TraceBatch {
  expect(batches).toHaveLength(1)
  return batches[0]!
}

describe('TraceSession keyboard timing', () => {
  it('records a normal dwell and keeps the first flight null', () => {
    const { session, batches } = harness()
    session.captureKeyDown({ key: 'a', code: 'KeyA', timeStamp: 1000 })
    session.captureKeyUp({ key: 'a', code: 'KeyA', timeStamp: 1060 })
    session.flush()

    const batch = onlyBatch(batches)
    const [down, up] = batch.events
    expect(down?.kind).toBe('keydown')
    expect(up?.kind).toBe('keyup')
    expect(down?.node_id).toBe('n_alpha')
    expect(down?.payload).toMatchObject({
      typing_key: true,
      flight_us: null,
      rollover: false,
      clock_source: 'event_timeStamp',
    })
    expect(up?.payload).toMatchObject({ typing_key: true, dwell_us: 60_000 })
    expect(down?.hw_ts_us).toBe(1_000_000)
    expect(up?.hw_ts_us).toBe(1_060_000)
  })

  it('records a positive flight from the previous typing keyup', () => {
    const { session, batches } = harness()
    session.captureKeyDown({ key: 'a', code: 'KeyA', timeStamp: 100 })
    session.captureKeyUp({ key: 'a', code: 'KeyA', timeStamp: 160 })
    session.captureKeyDown({ key: 'b', code: 'KeyB', timeStamp: 210 })
    session.flush()

    const second = onlyBatch(batches).events[2]
    expect(second?.kind).toBe('keydown')
    expect(second?.payload).toMatchObject({ flight_us: 50_000, rollover: false })
  })

  it('resolves a negative rollover flight once the previous keyup arrives', () => {
    const { session, batches } = harness()
    session.captureKeyDown({ key: 'a', code: 'KeyA', timeStamp: 100 })
    session.captureKeyDown({ key: 'b', code: 'KeyB', timeStamp: 140 })
    session.captureKeyUp({ key: 'a', code: 'KeyA', timeStamp: 180 })
    session.captureKeyUp({ key: 'b', code: 'KeyB', timeStamp: 200 })
    session.flush()

    const second = onlyBatch(batches).events[1]
    expect(second?.kind).toBe('keydown')
    expect(second?.payload).toMatchObject({ flight_us: -40_000, rollover: true })
  })

  it('counts repeat keys but excludes them from timing and never overwrites the held key', () => {
    const { session, batches } = harness()
    session.captureKeyDown({ key: 'a', code: 'KeyA', timeStamp: 100 })
    session.captureKeyDown({ key: 'a', code: 'KeyA', repeat: true, timeStamp: 150 })
    session.captureKeyUp({ key: 'a', code: 'KeyA', timeStamp: 200 })
    session.flush()

    const events = onlyBatch(batches).events
    expect(events).toHaveLength(3)
    expect(events[1]?.payload).toMatchObject({
      repeat: true,
      typing_key: true,
      flight_us: null,
      rollover: false,
    })
    expect(events[2]?.payload).toMatchObject({ dwell_us: 100_000 })
  })

  it('treats Shift as part of a typing key', () => {
    const { session, batches } = harness()
    session.captureKeyDown({ key: 'Shift', code: 'ShiftLeft', shiftKey: true, timeStamp: 100 })
    session.captureKeyDown({ key: 'A', code: 'KeyA', shiftKey: true, timeStamp: 120 })
    session.captureKeyUp({ key: 'A', code: 'KeyA', shiftKey: true, timeStamp: 180 })
    session.flush()

    const events = onlyBatch(batches).events
    expect(events[0]?.payload).toMatchObject({ typing_key: false })
    expect(events[1]?.payload).toMatchObject({
      typing_key: true,
      modifiers: { alt: false, ctrl: false, meta: false, shift: true },
    })
    expect(events[2]?.payload).toMatchObject({ dwell_us: 60_000 })
  })

  it('breaks flight after composition and does not time IME keys as typing keys', () => {
    const { session, batches } = harness()
    session.captureKeyDown({ key: 'a', code: 'KeyA', timeStamp: 100 })
    session.captureKeyUp({ key: 'a', code: 'KeyA', timeStamp: 160 })
    session.captureComposition('compositionstart', { data: '', timeStamp: 200 })
    session.captureKeyDown({ key: 'a', code: 'KeyA', isComposing: true, timeStamp: 210 })
    session.captureKeyUp({ key: 'a', code: 'KeyA', isComposing: true, timeStamp: 260 })
    session.captureComposition('compositionend', { data: 'あ', timeStamp: 300 })
    session.captureKeyDown({ key: 'b', code: 'KeyB', timeStamp: 350 })
    session.flush()

    const events = onlyBatch(batches).events
    expect(events[3]?.payload).toMatchObject({ typing_key: false, flight_us: null })
    expect(events[4]?.payload).toMatchObject({ typing_key: false, dwell_us: null })
    expect(events[6]?.payload).toMatchObject({ typing_key: true, flight_us: null, rollover: false })
  })
})

describe('PulseSession text, history, and clocks', () => {
  it('omits clipboard text by default but still records UTF-8 byte and line counts', () => {
    const { session, batches } = harness()
    session.capturePaste({
      timeStamp: 400,
      clipboardData: { getData: () => 'a\né' },
    })
    session.flush()
    const payload = onlyBatch(batches).events[0]!.payload as TransferPayload
    expect(payload.byte_length).toBe(4)
    expect(payload.line_count).toBe(2)
    expect(Object.prototype.hasOwnProperty.call(payload, 'text')).toBe(false)
  })

  it('includes clipboard text only when explicitly opted in', () => {
    const { session, batches } = harness({ captureClipboardText: true })
    session.capturePaste({
      timeStamp: 400,
      clipboardData: { getData: () => 'a\né' },
    })
    session.flush()
    expect(onlyBatch(batches).events[0]!.payload).toMatchObject({ text: 'a\né' })
  })

  it('records explicit undo and redo once each with their cause', () => {
    const { session, batches } = harness()
    session.recordUndo('command', { timeStamp: 500 })
    session.recordRedo('toolbar', { timeStamp: 600 })
    session.flush()
    const events = onlyBatch(batches).events
    expect(events.map(event => event.kind)).toEqual(['undo', 'redo'])
    expect(events[0]!.payload).toMatchObject({ cause: 'command', range: RANGE })
    expect(events[1]!.payload).toMatchObject({ cause: 'toolbar' })
  })

  it('maps historyUndo beforeinput to an undo record, not a duplicate beforeinput', () => {
    const { session, batches } = harness()
    session.captureBeforeInput({ inputType: 'historyUndo', timeStamp: 700 })
    session.flush()
    expect(onlyBatch(batches).events.map(event => event.kind)).toEqual(['undo'])
  })

  it('uses performance time only as the explicit finite-timestamp fallback', () => {
    const { session, batches } = harness({ nowMs: () => 1234 })
    session.captureSelectionChange()
    session.flush()
    const event = onlyBatch(batches).events[0]!
    expect(event.hw_ts_us).toBe(1_234_000)
    expect(event.payload).toMatchObject({ clock_source: 'performance_fallback' })
  })
})

describe('PulseSession batching and overflow', () => {
  it('flushes at the configured record threshold', () => {
    const { session, batches } = harness({ flushThreshold: 3 })
    for (let i = 0; i < 3; i += 1) session.captureSelectionChange()
    expect(batches).toHaveLength(1)
    expect(batches[0]!.close_reason).toBe('threshold')
    expect(batches[0]!.events.map(event => event.seq)).toEqual([1, 2, 3])
    expect(session.pendingCount).toBe(0)
  })

  it('flushes when the oldest buffered event reaches the interval', () => {
    const scheduled: Array<{ callback: () => void; delay: number }> = []
    const { session, batches } = harness({
      nowMs: () => 1000,
      scheduler: (callback: () => void, delay: number) => {
        scheduled.push({ callback, delay })
        return 1
      },
      cancelScheduler: () => {},
    })
    session.captureSelectionChange()
    expect(scheduled).toHaveLength(1)
    scheduled[0]!.callback()
    const batch = onlyBatch(batches)
    expect(batch.close_reason).toBe('interval')
  })

  it('evicts the oldest contiguous ranges and exposes the sequence gap after backpressure', () => {
    const { session, batches, setAccept } = harness({
      ringCapacity: 4,
      flushThreshold: 4,
    })
    setAccept(false)
    for (let i = 0; i < 6; i += 1) {
      session.captureSelectionChange()
    }
    expect(session.pendingCount).toBe(4)
    setAccept(true)
    expect(session.flush()).toBe(true)

    const batch = onlyBatch(batches)
    expect(batch.events.map(event => event.seq)).toEqual([3, 4, 5, 6])
    expect(batch.dropped).toEqual([{ from_seq: 1, to_seq: 2, count: 2 }])
    expect(batch.batch_seq).toBe(1)
    session.captureSelectionChange()
    session.flush()
    expect(batches[1]!.events.map(event => event.seq)).toEqual([7])
    expect(batches[1]!.batch_seq).toBe(2)
  })

  it('flushes and closes on detach, with a fresh session id and sequence on the next attach', () => {
    const first = harness({ flushThreshold: 999 })
    first.session.captureSelectionChange()
    first.session.detach()
    expect(first.batches).toHaveLength(1)
    expect(first.batches[0]!.close_reason).toBe('detach')

    const second = harness()
    second.session.captureSelectionChange()
    second.session.flush()
    expect(second.batches[0]!.session_id).not.toBe(first.batches[0]!.session_id)
    expect(second.batches[0]!.batch_seq).toBe(1)
    expect(second.batches[0]!.events[0]!.seq).toBe(1)
  })

  it('uses the documented default ring values', () => {
    expect(TRACE_DEFAULTS).toEqual({
      ring_capacity: 4096,
      flush_threshold: 128,
      flush_interval_us: 250_000,
    })
  })

  it('produces the same batch for the same synthetic inputs', () => {
    const run = () => {
      const output = harness({ sessionId: '00112233445566778899aabbccddeeff', nowMs: () => 2 })
      output.session.captureKeyDown({ key: 'a', code: 'KeyA', timeStamp: 1000 })
      output.session.captureKeyUp({ key: 'a', code: 'KeyA', timeStamp: 1050 })
      output.session.flush()
      return onlyBatch(output.batches)
    }
    expect(run()).toEqual(run())
  })
})

describe('zero-dependency L0 entrypoint', () => {
  it('keeps CodeMirror, Automerge, and Node imports out of the root trace entry', () => {
    const index = readFileSync(new URL('../src/index.ts', import.meta.url), 'utf8')
    const trace = readFileSync(new URL('../src/trace.ts', import.meta.url), 'utf8')
    const specifiers = (source: string) => [...source.matchAll(/from\s+['"]([^'"]+)['"]/g)]
      .map(match => match[1])
    for (const source of [index, trace]) {
      expect(specifiers(source).every(specifier => specifier?.startsWith('./'))).toBe(true)
      expect(source).not.toMatch(/(?:^|\n)\s*import\s*\(/)
    }
  })
})
