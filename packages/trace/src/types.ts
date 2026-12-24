// Exact JSON shapes from docs/TRACE_SCHEMA.md. Names cross the TS/Rust boundary
// without renaming.

export const TRACE_BATCH_SCHEMA = 'stet.trace.batch.v1' as const
/** Legacy v7 sidecar batch schema alias (`v8Field: false`). */
export const PULSE_BATCH_SCHEMA = 'stet.pulse.batch.v1' as const
export type TraceBatchSchema = typeof TRACE_BATCH_SCHEMA | typeof PULSE_BATCH_SCHEMA

export type ClockSource = 'event_timeStamp' | 'performance_fallback'

export interface ModifierState {
  alt: boolean
  ctrl: boolean
  meta: boolean
  shift: boolean
}

/** `offset` is a UTF-16 code-unit index into the node's projected text. */
export interface AnchorPoint {
  node_id: string
  offset: number
}

export interface SelectionRange {
  anchor: AnchorPoint
  head: AnchorPoint
  collapsed: boolean
}

export type TraceModality = 'keyboard' | 'dictation' | 'external_file_diff' | 'quoted_source'

export type TraceAdapter = 'codemirror6' | 'textarea' | 'dsh-slot' | 'tauri-webview'
export type PulseAdapter = TraceAdapter

export type TraceEventKind =
  | 'keydown'
  | 'keyup'
  | 'beforeinput'
  | 'selectionchange'
  | 'paste'
  | 'cut'
  | 'undo'
  | 'redo'
  | 'compositionstart'
  | 'compositionupdate'
  | 'compositionend'

export interface KeyDownPayload {
  clock_source: ClockSource
  key: string
  code: string
  repeat: boolean
  is_composing: boolean
  modifiers: ModifierState
  typing_key: boolean
  flight_us: number | null
  rollover: boolean
}

export interface KeyUpPayload {
  clock_source: ClockSource
  key: string
  code: string
  is_composing: boolean
  modifiers: ModifierState
  typing_key: boolean
  dwell_us: number | null
}

export interface BeforeInputPayload {
  clock_source: ClockSource
  input_type: string
  data: string | null
  is_composing: boolean
  range: SelectionRange | null
}

export interface SelectionChangePayload {
  clock_source: ClockSource
  range: SelectionRange | null
}

export interface TransferPayload {
  clock_source: ClockSource
  range: SelectionRange | null
  byte_length: number
  line_count: number
  /** Present only when capture_clipboard_text was explicitly opted into. */
  text?: string
}

export interface HistoryPayload {
  clock_source: ClockSource
  cause: 'keyboard' | 'command' | 'toolbar' | 'unknown'
  range: SelectionRange | null
}

export interface CompositionPayload {
  clock_source: ClockSource
  data: string
  range: SelectionRange | null
}

export interface TracePayloadMap {
  keydown: KeyDownPayload
  keyup: KeyUpPayload
  beforeinput: BeforeInputPayload
  selectionchange: SelectionChangePayload
  paste: TransferPayload
  cut: TransferPayload
  undo: HistoryPayload
  redo: HistoryPayload
  compositionstart: CompositionPayload
  compositionupdate: CompositionPayload
  compositionend: CompositionPayload
}

export type PulseEventKind = TraceEventKind
export type TracePayload = TracePayloadMap[TraceEventKind]
export type PulsePayload = TracePayload

export interface TraceEvent<K extends TraceEventKind = TraceEventKind> {
  session_id: string
  doc_id: string
  node_id: string | null
  seq: number
  hw_ts_us: number
  kind: K
  payload: TracePayloadMap[K]
  modality?: TraceModality
}
export type PulseEvent<K extends TraceEventKind = TraceEventKind> = TraceEvent<K>

export interface TraceDroppedRange {
  from_seq: number
  to_seq: number
  count: number
}
export type PulseDroppedRange = TraceDroppedRange

export type TraceCloseReason = 'threshold' | 'interval' | 'blur' | 'manual' | 'detach'
export type PulseCloseReason = TraceCloseReason

export interface TraceBatch {
  schema: TraceBatchSchema
  session_id: string
  doc_id: string
  batch_seq: number
  adapter: TraceAdapter
  flushed_at_hw_us: number
  close_reason: TraceCloseReason
  events: TraceEvent[]
  dropped: TraceDroppedRange[]
  modality?: TraceModality
}
export type PulseBatch = TraceBatch

/** `false` means backpressure: the sensor retains the batch and retries later. */
export type TraceSink = (batch: TraceBatch) => boolean | void
export type PulseSink = TraceSink
