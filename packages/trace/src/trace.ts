import type {
  BeforeInputPayload,
  ClockSource,
  CompositionPayload,
  HistoryPayload,
  KeyDownPayload,
  KeyUpPayload,
  ModifierState,
  PulseAdapter,
  PulseBatch,
  PulseCloseReason,
  PulseDroppedRange,
  PulseEvent,
  PulseEventKind,
  TracePayloadMap as PulsePayloadMap,
  PulseSink,
  SelectionChangePayload,
  SelectionRange,
  TraceBatchSchema,
  TransferPayload,
} from './types.ts'
import { TRACE_BATCH_SCHEMA } from './types.ts'

export const TRACE_DEFAULTS = {
  ring_capacity: 4096,
  flush_threshold: 128,
  flush_interval_us: 250_000,
} as const
export const PULSE_DEFAULTS = TRACE_DEFAULTS

export interface KeyboardLike {
  timeStamp?: number
  key: string
  code: string
  repeat?: boolean
  isComposing?: boolean
  altKey?: boolean
  ctrlKey?: boolean
  metaKey?: boolean
  shiftKey?: boolean
}

export interface BeforeInputLike {
  timeStamp?: number
  inputType: string
  data?: string | null
  isComposing?: boolean
}

export interface TransferLike {
  timeStamp?: number
  clipboardData?: { getData(type: string): string } | null
}

export interface CompositionLike {
  timeStamp?: number
  data?: string
}

export interface PulseOptions {
  docId: string
  adapter: PulseAdapter
  sink?: PulseSink
  /** Reads the live Automerge anchor range. Called on every capture, never cached. */
  getRange?: () => SelectionRange | null
  /** Optional selected-text fallback for cut events when the clipboard is empty. */
  getSelectedText?: () => string
  captureClipboardText?: boolean
  ringCapacity?: number
  flushThreshold?: number
  flushIntervalUs?: number
  /** Test seam; production must default to performance.now(), never Date.now(). */
  nowMs?: () => number
  /** Test seam for the opaque 128-bit session id. */
  sessionId?: string
  /** Test seam; defaults to document/crypto in the browser and Node's Web APIs in tests. */
  scheduler?: (callback: () => void, delayMs: number) => unknown
  cancelScheduler?: (handle: unknown) => void
  /** CM6 owns explicit history signals; its DOM adapter disables this generic fallback. */
  historyFromBeforeInput?: boolean
  /** Wire batch schema (`stet.trace.batch.v1` by default; `stet.pulse.batch.v1` for legacy v7). */
  batchSchema?: TraceBatchSchema
}
export type TraceOptions = PulseOptions

interface ClockValue {
  tsUs: number
  source: ClockSource
}

interface TypingDown {
  event: PulseEvent<'keydown'>
  code: string
  tsUs: number
  keyupUs: number | null
}

interface PendingFlight {
  target: PulseEvent<'keydown'>
  previous: TypingDown
}

const HEURISTIC_MODIFIER_KEYS = new Set([
  'Alt',
  'AltGraph',
  'CapsLock',
  'Control',
  'Fn',
  'FnLock',
  'Meta',
  'NumLock',
  'ScrollLock',
  'Shift',
  'Symbol',
  'SymbolLock',
])

function hex128(): string {
  const bytes = new Uint8Array(16)
  const cryptoApi = globalThis.crypto
  if (!cryptoApi || typeof cryptoApi.getRandomValues !== 'function') {
    throw new Error('@stet/trace requires crypto.getRandomValues for session ids.')
  }
  cryptoApi.getRandomValues(bytes)
  return Array.from(bytes, byte => byte.toString(16).padStart(2, '0')).join('')
}

function positiveInteger(name: string, value: number): number {
  if (!Number.isInteger(value) || value < 1) throw new RangeError(`${name} must be a positive integer.`)
  return value
}

function performanceNowMs(): number {
  const perf = globalThis.performance
  if (!perf || typeof perf.now !== 'function') {
    throw new Error('@stet/trace requires performance.now().')
  }
  return perf.now()
}

function modifierState(event: KeyboardLike): ModifierState {
  return {
    alt: Boolean(event.altKey),
    ctrl: Boolean(event.ctrlKey),
    meta: Boolean(event.metaKey),
    shift: Boolean(event.shiftKey),
  }
}

function isTypingKey(event: KeyboardLike): boolean {
  return !event.isComposing
    && !HEURISTIC_MODIFIER_KEYS.has(event.key)
    && event.key.length === 1
    && !event.ctrlKey
    && !event.metaKey
    && !event.altKey
}

function byteLength(text: string): number {
  return new TextEncoder().encode(text).byteLength
}

function lineCount(text: string): number {
  if (text.length === 0) return 0
  return text.split(/\r\n|\r|\n/).length
}

function ownerDocumentOf(target: EventTarget): Document | null {
  const candidate = target as unknown as { ownerDocument?: Document; getSelection?: unknown }
  if (typeof candidate.getSelection === 'function') return target as unknown as Document
  return candidate.ownerDocument ?? null
}

function eventNodeId(range: SelectionRange | null): string | null {
  return range?.anchor.node_id ?? null
}

function keyEventNodeId(range: SelectionRange | null): string | null {
  // The active end is the head. Range events, by contrast, use their anchor.
  return range?.head.node_id ?? range?.anchor.node_id ?? null
}

export class TraceSession {
  readonly sessionId: string
  readonly docId: string
  readonly adapter: PulseAdapter

  private readonly batchSchema: TraceBatchSchema
  private readonly sink: PulseSink
  private readonly getRange: () => SelectionRange | null
  private readonly getSelectedText: (() => string) | undefined
  private readonly captureClipboardText: boolean
  private readonly ringCapacity: number
  private readonly flushThreshold: number
  private readonly flushIntervalUs: number
  private readonly nowMs: () => number
  private readonly scheduler: (callback: () => void, delayMs: number) => unknown
  private readonly cancelScheduler: (handle: unknown) => void
  private readonly historyFromBeforeInput: boolean

  private seq = 0
  private batchSeq = 0
  private buffer: PulseEvent[] = []
  private dropped: PulseDroppedRange[] = []
  private active = true
  private attachedTarget: EventTarget | null = null
  private attachedDocument: Document | null = null
  private flushTimer: unknown = null
  private heldTyping = new Map<string, TypingDown>()
  private lastTypingDown: TypingDown | null = null
  private pendingFlights: PendingFlight[] = []
  private flightBreak = true

  constructor(options: PulseOptions) {
    if (typeof options.docId !== 'string' || options.docId.length === 0) {
      throw new TypeError('TraceOptions.docId must be a non-empty string.')
    }
    this.docId = options.docId
    this.adapter = options.adapter
    this.batchSchema = options.batchSchema ?? TRACE_BATCH_SCHEMA
    this.sessionId = options.sessionId ?? hex128()
    this.sink = options.sink ?? (() => true)
    this.getRange = options.getRange ?? (() => null)
    this.getSelectedText = options.getSelectedText
    this.captureClipboardText = options.captureClipboardText === true
    this.ringCapacity = positiveInteger('ringCapacity', options.ringCapacity ?? PULSE_DEFAULTS.ring_capacity)
    this.flushThreshold = positiveInteger('flushThreshold', options.flushThreshold ?? PULSE_DEFAULTS.flush_threshold)
    this.flushIntervalUs = positiveInteger('flushIntervalUs', options.flushIntervalUs ?? PULSE_DEFAULTS.flush_interval_us)
    this.nowMs = options.nowMs ?? performanceNowMs
    this.scheduler = options.scheduler ?? ((callback, delayMs) => setTimeout(callback, delayMs))
    this.cancelScheduler = options.cancelScheduler ?? (handle => clearTimeout(handle as ReturnType<typeof setTimeout>))
    this.historyFromBeforeInput = options.historyFromBeforeInput !== false
  }

  /** Number of records still held in the batch, excluding explicitly dropped records. */
  get pendingCount(): number {
    return this.buffer.length
  }

  /** Deliver and clear the current batch. `false` means the sink applied backpressure. */
  flush(reason: PulseCloseReason = 'manual'): boolean {
    return this.tryFlush(reason)
  }

  /**
   * Subscribe DOM listeners for one explicitly opted-in surface. Call detach() when
   * that surface stops being the active composer. The session may be attached once.
   */
  attach(target: EventTarget): this {
    if (!this.active) throw new Error('Cannot attach a detached PulseSession; create a new session.')
    if (this.attachedTarget) throw new Error('This PulseSession is already attached.')
    this.attachedTarget = target
    this.attachedDocument = ownerDocumentOf(target)

    target.addEventListener('keydown', this.onKeyDown)
    target.addEventListener('keyup', this.onKeyUp)
    target.addEventListener('beforeinput', this.onBeforeInput)
    target.addEventListener('paste', this.onPaste)
    target.addEventListener('cut', this.onCut)
    target.addEventListener('compositionstart', this.onCompositionStart)
    target.addEventListener('compositionupdate', this.onCompositionUpdate)
    target.addEventListener('compositionend', this.onCompositionEnd)
    target.addEventListener('blur', this.onBlur)
    this.attachedDocument?.addEventListener('selectionchange', this.onSelectionChange)
    return this
  }

  detach(): void {
    if (!this.active) return
    this.clearTiming()
    this.flush('detach')
    this.active = false
    const target = this.attachedTarget
    if (target) {
      target.removeEventListener('keydown', this.onKeyDown)
      target.removeEventListener('keyup', this.onKeyUp)
      target.removeEventListener('beforeinput', this.onBeforeInput)
      target.removeEventListener('paste', this.onPaste)
      target.removeEventListener('cut', this.onCut)
      target.removeEventListener('compositionstart', this.onCompositionStart)
      target.removeEventListener('compositionupdate', this.onCompositionUpdate)
      target.removeEventListener('compositionend', this.onCompositionEnd)
      target.removeEventListener('blur', this.onBlur)
    }
    this.attachedDocument?.removeEventListener('selectionchange', this.onSelectionChange)
    this.attachedTarget = null
    this.attachedDocument = null
    this.clearTimer()
    this.pendingFlights = []
  }

  /** Capture a raw keyboard event. Public so headless adapters can drive the same state machine. */
  captureKeyDown(event: KeyboardLike): void {
    if (!this.active) return
    const clock = this.clock(event)
    const range = this.range()
    const isComposing = Boolean(event.isComposing)
    const typing = isTypingKey(event)
    const repeat = Boolean(event.repeat)
    let flight: number | null = null
    let rollover = false
    let record: TypingDown | null = null

    if (typing && !repeat) {
      const previous = this.lastTypingDown
      if (this.flightBreak || previous === null) {
        flight = null
        rollover = false
      } else if (previous.keyupUs !== null) {
        flight = clock.tsUs - previous.keyupUs
        rollover = flight < 0
      } else {
        flight = null
        rollover = true
      }

      const payload: KeyDownPayload = {
        clock_source: clock.source,
        key: event.key,
        code: event.code,
        repeat: false,
        is_composing: isComposing,
        modifiers: modifierState(event),
        typing_key: true,
        flight_us: flight,
        rollover,
      }
      const stored = this.push('keydown', payload, keyEventNodeId(range), clock)
      record = { event: stored, code: event.code, tsUs: clock.tsUs, keyupUs: null }
      if (flight === null && rollover && previous !== null) {
        this.pendingFlights.push({ target: stored, previous })
      }
      this.lastTypingDown = record
      this.heldTyping.set(event.code, record)
      this.flightBreak = false
    } else {
      const payload: KeyDownPayload = {
        clock_source: clock.source,
        key: event.key,
        code: event.code,
        repeat,
        is_composing: isComposing,
        modifiers: modifierState(event),
        typing_key: typing,
        flight_us: null,
        rollover: false,
      }
      this.push('keydown', payload, keyEventNodeId(range), clock)
    }
  }

  captureKeyUp(event: KeyboardLike): void {
    if (!this.active) return
    const clock = this.clock(event)
    const range = this.range()
    const isComposing = Boolean(event.isComposing)
    const typing = isTypingKey(event)
    let dwell: number | null = null
    if (typing) {
      const down = this.heldTyping.get(event.code)
      if (down) {
        dwell = clock.tsUs - down.tsUs
        if (dwell < 0) dwell = null
        down.keyupUs = clock.tsUs
        this.heldTyping.delete(event.code)
        this.resolvePendingFlights(down, clock.tsUs)
      }
    }
    const payload: KeyUpPayload = {
      clock_source: clock.source,
      key: event.key,
      code: event.code,
      is_composing: isComposing,
      modifiers: modifierState(event),
      typing_key: typing,
      dwell_us: dwell,
    }
    this.push('keyup', payload, keyEventNodeId(range), clock)
  }

  captureBeforeInput(event: BeforeInputLike): void {
    if (!this.active) return
    if (event.inputType === 'historyUndo' || event.inputType === 'historyRedo') {
      if (this.historyFromBeforeInput) {
        this.recordHistory(
          event.inputType === 'historyUndo' ? 'undo' : 'redo',
          'keyboard',
          event.timeStamp === undefined ? undefined : { timeStamp: event.timeStamp },
        )
      }
      return
    }
    const clock = this.clock(event)
    const range = this.range()
    const payload: BeforeInputPayload = {
      clock_source: clock.source,
      input_type: event.inputType,
      data: typeof event.data === 'string' ? event.data : null,
      is_composing: Boolean(event.isComposing),
      range,
    }
    this.push('beforeinput', payload, eventNodeId(range), clock)
  }

  captureSelectionChange(range = this.range()): void {
    if (!this.active) return
    const clock = this.clock()
    const payload: SelectionChangePayload = {
      clock_source: clock.source,
      range,
    }
    this.push('selectionchange', payload, eventNodeId(range), clock)
  }

  capturePaste(event: TransferLike): void {
    this.captureTransfer('paste', event)
  }

  captureCut(event: TransferLike): void {
    this.captureTransfer('cut', event)
  }

  captureComposition(kind: 'compositionstart' | 'compositionupdate' | 'compositionend', event: CompositionLike): void {
    if (!this.active) return
    if (kind === 'compositionstart' || kind === 'compositionend') {
      this.breakTiming()
    }
    const clock = this.clock(event)
    const range = this.range()
    const payload: CompositionPayload = {
      clock_source: clock.source,
      data: event.data ?? '',
      range,
    }
    this.push(kind, payload, eventNodeId(range), clock)
  }

  recordUndo(cause: HistoryPayload['cause'] = 'command', event?: { timeStamp?: number }): void {
    this.recordHistory('undo', cause, event)
  }

  recordRedo(cause: HistoryPayload['cause'] = 'command', event?: { timeStamp?: number }): void {
    this.recordHistory('redo', cause, event)
  }

  private recordHistory(
    kind: 'undo' | 'redo',
    cause: HistoryPayload['cause'],
    event?: { timeStamp?: number },
  ): void {
    if (!this.active) return
    const clock = this.clock(event)
    const range = this.range()
    const payload: HistoryPayload = {
      clock_source: clock.source,
      cause,
      range,
    }
    this.push(kind, payload, eventNodeId(range), clock)
  }

  private captureTransfer(kind: 'paste' | 'cut', event: TransferLike): void {
    if (!this.active) return
    const clock = this.clock(event)
    const range = this.range()
    let text = ''
    try {
      text = event.clipboardData?.getData('text/plain') ?? ''
    } catch {
      text = ''
    }
    if (text.length === 0 && kind === 'cut') text = this.getSelectedText?.() ?? ''
    const payload: TransferPayload = {
      clock_source: clock.source,
      range,
      byte_length: byteLength(text),
      line_count: lineCount(text),
      ...(this.captureClipboardText ? { text } : {}),
    }
    this.push(kind, payload, eventNodeId(range), clock)
  }

  private onKeyDown = (event: Event): void => {
    this.captureKeyDown(event as unknown as KeyboardLike)
  }

  private onKeyUp = (event: Event): void => {
    this.captureKeyUp(event as unknown as KeyboardLike)
  }

  private onBeforeInput = (event: Event): void => {
    this.captureBeforeInput(event as unknown as BeforeInputLike)
  }

  private onPaste = (event: Event): void => {
    this.capturePaste(event as unknown as TransferLike)
  }

  private onCut = (event: Event): void => {
    this.captureCut(event as unknown as TransferLike)
  }

  private onCompositionStart = (event: Event): void => {
    this.captureComposition('compositionstart', event as unknown as CompositionLike)
  }

  private onCompositionUpdate = (event: Event): void => {
    this.captureComposition('compositionupdate', event as unknown as CompositionLike)
  }

  private onCompositionEnd = (event: Event): void => {
    this.captureComposition('compositionend', event as unknown as CompositionLike)
  }

  private onBlur = (): void => {
    if (!this.active) return
    this.breakTiming()
    this.tryFlush('blur')
  }

  private onSelectionChange = (): void => {
    if (!this.active || !this.selectionTouchesTarget()) return
    this.captureSelectionChange()
  }

  private selectionTouchesTarget(): boolean {
    const target = this.attachedTarget
    const doc = this.attachedDocument
    if (!target || !doc) return false
    const active = doc.activeElement
    if (active === target) return true
    const root = target as unknown as { contains?: (node: Node | null) => boolean }
    if (active && root.contains?.(active)) return true
    const selection = typeof doc.getSelection === 'function' ? doc.getSelection() : null
    return Boolean(selection && (
      root.contains?.(selection.anchorNode)
      || root.contains?.(selection.focusNode)
      || selection.anchorNode === target
      || selection.focusNode === target
    ))
  }

  private clock(event?: { timeStamp?: number }): ClockValue {
    const timestamp = event?.timeStamp
    if (typeof timestamp === 'number' && Number.isFinite(timestamp)) {
      return { tsUs: Math.round(timestamp * 1000), source: 'event_timeStamp' }
    }
    return { tsUs: Math.round(this.nowMs() * 1000), source: 'performance_fallback' }
  }

  private range(): SelectionRange | null {
    return this.getRange() ?? null
  }

  private push<K extends PulseEventKind>(
    kind: K,
    payload: PulsePayloadMap[K],
    nodeId: string | null,
    clock: ClockValue,
  ): PulseEvent<K> {
    if (this.buffer.length >= this.ringCapacity) {
      const accepted = this.tryFlush('threshold')
      if (!accepted) this.evictOldest()
    }
    this.seq += 1
    const event: PulseEvent<K> = {
      session_id: this.sessionId,
      doc_id: this.docId,
      node_id: nodeId,
      seq: this.seq,
      hw_ts_us: clock.tsUs,
      kind,
      payload,
    }
    this.buffer.push(event as unknown as PulseEvent)
    if (this.buffer.length >= this.flushThreshold) this.tryFlush('threshold')
    this.armInterval()
    return event
  }

  private tryFlush(reason: PulseCloseReason): boolean {
    if (this.buffer.length === 0 && this.dropped.length === 0) return true
    const batch: PulseBatch = {
      schema: this.batchSchema,
      session_id: this.sessionId,
      doc_id: this.docId,
      batch_seq: this.batchSeq + 1,
      adapter: this.adapter,
      flushed_at_hw_us: Math.round(this.nowMs() * 1000),
      close_reason: reason,
      events: this.buffer,
      dropped: this.dropped,
    }
    let accepted = true
    try {
      accepted = this.sink(batch) !== false
    } catch {
      accepted = false
    }
    if (!accepted) {
      this.armInterval()
      return false
    }
    this.batchSeq += 1
    this.buffer = []
    this.dropped = []
    this.clearTimer()
    return true
  }

  private evictOldest(): void {
    const event = this.buffer.shift()
    if (!event) return
    const last = this.dropped[this.dropped.length - 1]
    if (last && last.to_seq + 1 === event.seq) {
      last.to_seq = event.seq
      last.count += 1
    } else {
      this.dropped.push({ from_seq: event.seq, to_seq: event.seq, count: 1 })
    }
  }

  private armInterval(): void {
    if (this.flushTimer !== null || this.buffer.length === 0) return
    const oldest = this.buffer[0]
    if (!oldest) return
    const dueMs = oldest.hw_ts_us / 1000 + this.flushIntervalUs / 1000
    const delay = Math.max(1, Math.ceil(dueMs - this.nowMs()))
    this.flushTimer = this.scheduler(() => {
      this.flushTimer = null
      this.tryFlush('interval')
      if (this.buffer.length > 0) this.retryIntervalLater()
    }, delay)
  }

  private retryIntervalLater(): void {
    if (this.flushTimer !== null || this.buffer.length === 0) return
    this.flushTimer = this.scheduler(() => {
      this.flushTimer = null
      this.tryFlush('interval')
      if (this.buffer.length > 0) this.retryIntervalLater()
    }, Math.max(1, Math.ceil(this.flushIntervalUs / 1000)))
  }

  private clearTimer(): void {
    if (this.flushTimer === null) return
    try {
      this.cancelScheduler(this.flushTimer)
    } catch {
      // A stale timer cannot invalidate buffered records.
    }
    this.flushTimer = null
  }

  private resolvePendingFlights(previous: TypingDown, keyupUs: number): void {
    if (this.pendingFlights.length === 0) return
    const keep: PendingFlight[] = []
    for (const pending of this.pendingFlights) {
      if (pending.previous !== previous) {
        keep.push(pending)
        continue
      }
      const stillBuffered = this.buffer.includes(pending.target)
      if (!stillBuffered) continue
      const flight = pending.target.hw_ts_us - keyupUs
      pending.target.payload.flight_us = flight
      pending.target.payload.rollover = flight < 0
    }
    this.pendingFlights = keep
  }

  private breakTiming(): void {
    this.heldTyping.clear()
    this.lastTypingDown = null
    this.pendingFlights = []
    this.flightBreak = true
  }

  private clearTiming(): void {
    this.breakTiming()
  }
}

export { TraceSession as PulseSession }

export function attachTrace(target: EventTarget, options: TraceOptions): TraceSession {
  return new TraceSession(options).attach(target)
}

export const attachPulse = attachTrace
