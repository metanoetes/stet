//! Data types shared by the deterministic Layer 2 burst analyzer.
//!
//! Every type here is plain `serde` data: no handles, clocks, or I/O. The JSON
//! field names of [`BurstThresholds`] and [`DiffSnapshot`] are the names in
//! `docs/TRACE_SCHEMA.md` §5 and cross the TypeScript/Rust boundary unchanged.

use serde::{Deserialize, Serialize};

/// The `schema` value stamped on every [`DiffSnapshot`].
pub const SNAPSHOT_SCHEMA: &str = "stet.burst.v1";

/// Default pause threshold (8.0 seconds): a gap **strictly greater** than this closes a burst.
pub const DEFAULT_PAUSE_US: u64 = 8_000_000;
/// Default deleted-scalar count at which one delete closes a burst (strict `>`).
pub const DEFAULT_BIG_DELETE_CHARS: u64 = 20;
/// Default trailing window for same-node rewrite and undo/redo history, in µs.
pub const DEFAULT_REWRITE_WINDOW_US: u64 = 600_000_000;
/// Default internal gap at or above which the burst has a stall gap.
pub const DEFAULT_STALL_GAP_US: u64 = 1_500_000;
/// Default minimum flight threshold for a rhythm break.
pub const DEFAULT_RHYTHM_BREAK_FLOOR_US: u64 = 500_000;
/// Default multiplier of the burst's median positive flight for a rhythm break.
pub const DEFAULT_RHYTHM_BREAK_FACTOR: u64 = 2;
/// Default minimum insertion count for the delete/insert ratio friction rule.
pub const DEFAULT_HIGH_FRICTION_MIN_CHARS_INSERTED: u64 = 40;
/// Default delete/insert ratio for the ratio friction rule (`>=`).
pub const DEFAULT_HIGH_FRICTION_DEL_INS_RATIO: f64 = 0.5;
/// Default rewrite count that is high friction (`>=`).
pub const DEFAULT_HIGH_FRICTION_REWRITE_COUNT: u64 = 3;
/// Default undo/redo oscillation count that is high friction (`>=`).
pub const DEFAULT_HIGH_FRICTION_OSCILLATIONS: u64 = 2;
/// Default rhythm-break count that is high friction (`>=`).
pub const DEFAULT_HIGH_FRICTION_RHYTHM_BREAKS: u64 = 3;
/// Default stall-gap count that is high friction (`>=`).
pub const DEFAULT_HIGH_FRICTION_STALL_GAPS: u64 = 2;
/// Lowest `pause_us` accepted by the contract's configurable range.
pub const PAUSE_US_MIN: u64 = 3_000_000;
/// Highest `pause_us` accepted by the contract's configurable range.
pub const PAUSE_US_MAX: u64 = 15_000_000;

/// The thresholds stored with each snapshot.
///
/// Field names and units are exactly those of the committed `stet.burst.v1`
/// JSON. The defaults are the §5 defaults; history keeps the values passed to
/// the analyzer, so changing these defaults never rewrites a past snapshot.
/// `pause_us` is configurable only in `3_000_000..=15_000_000`; use
/// [`BurstThresholds::validate`] at the settings boundary. The analyzer itself
/// is pure and simply applies the thresholds it is handed.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BurstThresholds {
    /// Close when the gap is strictly greater than this many microseconds.
    pub pause_us: u64,
    /// Close when one delete removes strictly more than this many scalar values.
    pub big_delete_chars: u64,
    /// Trailing window for same-post, same-node rewrite/oscillation counts.
    pub rewrite_window_us: u64,
    /// Internal L0 gap at or above this many microseconds is a stall gap.
    pub stall_gap_us: u64,
    /// Minimum flight threshold for a rhythm break.
    pub rhythm_break_floor_us: u64,
    /// Multiplier of the burst's median positive flight for a rhythm break.
    pub rhythm_break_factor: u64,
    /// Minimum insertions for the delete/insert ratio friction rule.
    pub high_friction_min_chars_inserted: u64,
    /// Delete/insert ratio for the ratio friction rule.
    pub high_friction_del_ins_ratio: f64,
    /// Rewrite count that is high friction.
    pub high_friction_rewrite_count: u64,
    /// Undo/redo oscillation count that is high friction.
    pub high_friction_oscillations: u64,
    /// Rhythm-break count that is high friction.
    pub high_friction_rhythm_breaks: u64,
    /// Stall-gap count that is high friction.
    pub high_friction_stall_gaps: u64,
}

impl Default for BurstThresholds {
    fn default() -> Self {
        Self {
            pause_us: DEFAULT_PAUSE_US,
            big_delete_chars: DEFAULT_BIG_DELETE_CHARS,
            rewrite_window_us: DEFAULT_REWRITE_WINDOW_US,
            stall_gap_us: DEFAULT_STALL_GAP_US,
            rhythm_break_floor_us: DEFAULT_RHYTHM_BREAK_FLOOR_US,
            rhythm_break_factor: DEFAULT_RHYTHM_BREAK_FACTOR,
            high_friction_min_chars_inserted: DEFAULT_HIGH_FRICTION_MIN_CHARS_INSERTED,
            high_friction_del_ins_ratio: DEFAULT_HIGH_FRICTION_DEL_INS_RATIO,
            high_friction_rewrite_count: DEFAULT_HIGH_FRICTION_REWRITE_COUNT,
            high_friction_oscillations: DEFAULT_HIGH_FRICTION_OSCILLATIONS,
            high_friction_rhythm_breaks: DEFAULT_HIGH_FRICTION_RHYTHM_BREAKS,
            high_friction_stall_gaps: DEFAULT_HIGH_FRICTION_STALL_GAPS,
        }
    }
}

impl BurstThresholds {
    /// Checks the one range the contract restricts: `pause_us` is allowed only
    /// in [`PAUSE_US_MIN`]..=[`PAUSE_US_MAX`]. Other values are legal inputs to
    /// the pure analyzer; the store owns settings validation.
    pub fn validate(&self) -> Result<(), BurstThresholdError> {
        if (PAUSE_US_MIN..=PAUSE_US_MAX).contains(&self.pause_us) {
            Ok(())
        } else {
            Err(BurstThresholdError::PauseOutOfRange(self.pause_us))
        }
    }
}

/// Error returned by [`BurstThresholds::validate`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BurstThresholdError {
    /// `pause_us` was outside the permitted 3–15 second configuration range.
    #[error("pause_us must be in 3000000..=15000000, got {0}")]
    PauseOutOfRange(u64),
}

/// The `ModifierState` payload object carried by L0 key and editor events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModifierState {
    /// Alt was held.
    pub alt: bool,
    /// Control was held.
    pub ctrl: bool,
    /// Meta/Command was held.
    pub meta: bool,
    /// Shift was held (Shift is allowed for a typing key).
    pub shift: bool,
}

/// L0 pulse kinds that can contribute timing or a closing trigger to a burst.
///
/// The serde names are the exact `kind` strings of the canonical L0 envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum L0Kind {
    /// A physical key went down (`keydown`).
    #[serde(rename = "keydown")]
    KeyDown,
    /// A physical key went up (`keyup`).
    #[serde(rename = "keyup")]
    KeyUp,
    /// A DOM beforeinput event (`beforeinput`); carries no L2 metric of its own.
    #[serde(rename = "beforeinput")]
    BeforeInput,
    /// A selection change (`selectionchange`); carries no L2 metric of its own.
    #[serde(rename = "selectionchange")]
    SelectionChange,
    /// A paste; `line_count > 1` is a block paste and closes its burst.
    #[serde(rename = "paste")]
    Paste,
    /// A cut; only an accompanying L1 delete can make it a big delete.
    #[serde(rename = "cut")]
    Cut,
    /// An explicit undo record. Like every explicit undo it closes its burst.
    #[serde(rename = "undo")]
    Undo,
    /// An explicit redo record. Redo never closes a burst.
    #[serde(rename = "redo")]
    Redo,
    /// IME composition started; this begins a timing break.
    #[serde(rename = "compositionstart")]
    CompositionStart,
    /// IME composition updated; no timing effect.
    #[serde(rename = "compositionupdate")]
    CompositionUpdate,
    /// IME composition ended; this closes a timing segment.
    #[serde(rename = "compositionend")]
    CompositionEnd,
}

/// The L0 payload fields the burst analyzer consumes.
///
/// This is a subset that deserializes from the canonical payload JSON: unknown
/// payload fields (and the envelope fields around it) are ignored. L0's own
/// derived `dwell_us`/`flight_us`/`rollover` values are deliberately not read;
/// L2 derives those from the raw key events and excludes cross-burst pairs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct L0Payload {
    /// The printed key (one scalar value for a typing key).
    pub key: Option<String>,
    /// The physical key code used to pair keydown with keyup.
    pub code: Option<String>,
    /// True for an auto-repeat keydown. Repeat events never enter timing.
    pub repeat: bool,
    /// True while an IME composition is active.
    pub is_composing: bool,
    /// Modifier state recorded by the sensor.
    pub modifiers: ModifierState,
    /// The sensor's `typing_key` flag: not composing, not a modifier, one-character
    /// key, and no Ctrl/Meta/Alt held (Shift is allowed).
    pub typing_key: bool,
    /// Line count carried by a paste/cut payload. Only paste uses it here.
    pub line_count: Option<u32>,
}

impl L0Payload {
    /// Whether this record is a typing key per `docs/TRACE_SCHEMA.md` §4: the sensor's
    /// `typing_key` flag is set and the event is not part of a composition.
    /// Repeat is a keydown-only exclusion applied by [`Self::is_typing_keydown`].
    pub fn is_typing_key(&self) -> bool {
        self.typing_key && !self.is_composing
    }

    /// Whether this is a non-repeat typing keydown eligible for dwell/flight timing.
    pub fn is_typing_keydown(&self) -> bool {
        self.is_typing_key() && !self.repeat
    }

    /// Whether this is a typing keyup eligible for dwell timing.
    pub fn is_typing_keyup(&self) -> bool {
        self.is_typing_key()
    }
}

/// One L0 pulse record reduced to the fields L2 uses.
///
/// This deserializes directly from a canonical L0 event object
/// (`{"kind": ..., "payload": ...}`), ignoring the envelope fields that
/// [`BurstEvent`] carries instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L0Event {
    /// The kind of pulse record.
    pub kind: L0Kind,
    /// The payload fields consumed by the analyzer.
    #[serde(default)]
    pub payload: L0Payload,
}

/// One Layer 1 text diff: the inserted and deleted text of a committed change.
///
/// Both strings are counted in Unicode scalar values with `str::chars().count()`;
/// byte length and UTF-16 length are never used. Empty strings are allowed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct L1Edit {
    /// Text inserted by the change.
    pub inserted: String,
    /// Text deleted by the change.
    pub deleted: String,
}

/// Structural signals that are not L0 pulse kinds and cannot be derived from a
/// text diff alone. They fuse onto an event and take part in closing precedence:
/// `ai_resolution` then `enter` then `paste` then `big_delete` then `undo`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StructuralSignals {
    /// An AI card was accepted or dismissed. This is the highest-priority
    /// structural close reason.
    pub ai_resolution: bool,
    /// A paragraph split / ATX-heading change. Closes after `ai_resolution`.
    pub enter: bool,
    /// An explicit undo record (the L1 form of the explicit undo signal).
    /// Counts once even if the same event also carries an L0 `undo` record.
    pub undo: bool,
    /// An explicit redo record (the L1 form). Redo never closes a burst.
    pub redo: bool,
}

/// One ordered event in the fused L0 + L1 input stream.
///
/// The caller orders the slice (the store orders by pulse `seq` and Layer 1
/// `tx_id`; the analyzer trusts slice order and processes it once, left to
/// right). An event may carry an L0 pulse record, a Layer 1 edit, explicit
/// structural signals, or any combination; that lets one event be, for example,
/// an `ai_resolution` that also deleted more than `big_delete_chars` scalars.
///
/// `node_id` and `tx_id` are optional because the L0 envelope permits a null
/// anchor and pulse events have no transaction id of their own. A draft
/// snapshot records `None` for a missing node or transaction range; the store
/// must supply at least one `tx_id` per burst it persists (set it on whatever
/// event represents the transaction, including a pure L0 event if needed).
///
/// A stream should normally be one post. If posts are mixed, a change of
/// `post_id` is treated as a `node_jump` so one snapshot never spans two posts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BurstEvent {
    /// The post (`doc_id`) this event belongs to.
    pub post_id: String,
    /// Persistent node anchor at capture, or `None` when no live anchor existed.
    #[serde(default)]
    pub node_id: Option<String>,
    /// The Layer 1 transaction id associated with this event, when there is one.
    #[serde(default)]
    pub tx_id: Option<i64>,
    /// Hardware clock timestamp of the source event in microseconds.
    pub hw_ts_us: u64,
    /// The L0 pulse part of this event, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pulse: Option<L0Event>,
    /// The Layer 1 text diff part of this event, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<L1Edit>,
    /// Explicit structural signals carried by this event.
    #[serde(default)]
    pub signals: StructuralSignals,
}

/// Why a burst closed. Serde names are the `close_reason` values allowed by
/// the `bursts` table; `redo` is deliberately absent because redo never closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    /// The next event's timestamp was strictly more than `pause_us` later.
    Pause,
    /// The next event addressed a different node (or post).
    NodeJump,
    /// A paragraph split / ATX-heading change closed the burst it belongs to.
    Enter,
    /// A block paste (`line_count > 1`) closed the burst it belongs to.
    Paste,
    /// A delete/paste replacement removed strictly more than `big_delete_chars`.
    BigDelete,
    /// An explicit undo record closed the burst it belongs to.
    Undo,
    /// An AI card accept/dismiss closed the burst it belongs to.
    AiResolution,
}

/// A nearest-rank biometric summary `{ n, min_us, p50_us, p95_us, max_us }`.
///
/// Samples are signed microseconds for flight, so `min_us` on a flight summary
/// may be negative. For `n == 0` all four numeric fields are `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    /// Number of samples.
    pub n: u64,
    /// Smallest sample, or `None` when `n == 0`.
    pub min_us: Option<i64>,
    /// Nearest-rank 50th percentile, or `None` when `n == 0`.
    pub p50_us: Option<i64>,
    /// Nearest-rank 95th percentile, or `None` when `n == 0`.
    pub p95_us: Option<i64>,
    /// Largest sample, or `None` when `n == 0`.
    pub max_us: Option<i64>,
}

impl Summary {
    /// Summarises `samples` with the contract's nearest-rank percentiles:
    /// for ascending samples of length `n`, percentile `p` is
    /// `sorted[ceil(p / 100 * n) - 1]`. The input order is not significant.
    pub fn from_samples(mut samples: Vec<i64>) -> Self {
        samples.sort_unstable();
        let n = samples.len();
        if n == 0 {
            return Self {
                n: 0,
                min_us: None,
                p50_us: None,
                p95_us: None,
                max_us: None,
            };
        }
        Self {
            n: n as u64,
            min_us: Some(samples[0]),
            p50_us: Some(samples[nearest_rank_index(50, n)]),
            p95_us: Some(samples[nearest_rank_index(95, n)]),
            max_us: Some(samples[n - 1]),
        }
    }
}

/// Zero-based index for the contract's nearest-rank percentile. `n` must be > 0.
pub(crate) fn nearest_rank_index(percent: u64, n: usize) -> usize {
    let rank = (percent as u128 * n as u128).div_ceil(100);
    rank.max(1) as usize - 1
}

/// The deterministic Layer 2 output for one closed burst.
///
/// `schema` and the field names/serialization shape are the committed
/// `stet.burst.v1` shape from `docs/TRACE_SCHEMA.md` §5. A snapshot produced by the pure
/// analyzer is a **draft**: [`DiffSnapshot::burst_id`] is `None` because the
/// store assigns the id after the deterministic result. Call
/// [`DiffSnapshot::with_burst_id`] before persisting; with an id set, the JSON
/// has the committed `"burst_id": <integer>` member. When a burst contains no
/// anchored node or no transaction id, those optional members are `null`; the
/// store should attach them before persisting (a durable `bursts` row requires
/// a non-null node and transaction range).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffSnapshot {
    /// Always `"stet.burst.v1"`.
    #[serde(default = "snapshot_schema")]
    pub schema: String,
    /// Store-assigned id. `None` on a pure draft; omitted from draft JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_id: Option<i64>,
    /// The post (`doc_id`) the burst belongs to.
    pub post_id: String,
    /// The persistent node anchor; `None` only when the input had no anchor.
    #[serde(default)]
    pub node_id: Option<String>,
    /// First (in event order) non-null transaction id in the burst.
    #[serde(default)]
    pub tx_first: Option<i64>,
    /// Last (in event order) non-null transaction id in the burst.
    #[serde(default)]
    pub tx_last: Option<i64>,
    /// First event's hardware timestamp.
    pub t_start_hw_us: u64,
    /// Last event's hardware timestamp; never an observer/flush clock.
    pub t_end_hw_us: u64,
    /// Which rule closed the burst.
    pub close_reason: CloseReason,
    /// Unicode scalar values inserted by Layer 1 diffs in the burst.
    pub chars_inserted: u64,
    /// Unicode scalar values deleted by Layer 1 diffs in the burst.
    pub chars_deleted: u64,
    /// `chars_deleted / chars_inserted`, or `None` when nothing was inserted.
    pub del_ins_ratio: Option<f64>,
    /// Revision bursts on the same post and node in the trailing window,
    /// including this burst when it is a revision.
    pub rewrite_count: u64,
    /// Explicit undo records in this burst.
    pub undo_count: u64,
    /// Explicit redo records in this burst.
    pub redo_count: u64,
    /// Direction changes in same-post/same-node undo/redo history in the
    /// trailing window, including the current record.
    pub undo_redo_oscillations: u64,
    /// Typing-key dwell summary.
    pub dwell: Summary,
    /// Adjacent-typing-keydown flight summary (signed; negative is rollover).
    pub flight: Summary,
    /// Number of negative flights.
    pub rollover_count: u64,
    /// `rollover_count / flight.n`, or `None` when `flight.n == 0`.
    pub rollover_rate: Option<f64>,
    /// Non-rollover flights strictly above the burst's rhythm threshold.
    pub rhythm_breaks: u64,
    /// Internal L0 gaps at or above `stall_gap_us`.
    pub stall_gaps: u64,
    /// Largest adjacent L0 gap in the burst, or 0 with fewer than two L0 events.
    pub max_gap_us: u64,
    /// True when any stored high-friction rule holds.
    pub high_friction: bool,
    /// The exact thresholds used to compute this snapshot.
    pub thresholds: BurstThresholds,
}

fn snapshot_schema() -> String {
    SNAPSHOT_SCHEMA.to_string()
}

impl DiffSnapshot {
    /// Sets the store-assigned `burst_id`, returning the committed-shape value.
    pub fn with_burst_id(mut self, burst_id: i64) -> Self {
        self.burst_id = Some(burst_id);
        self
    }

    /// A revision burst has both inserted and deleted at least one scalar value.
    pub fn is_revision(&self) -> bool {
        self.chars_inserted > 0 && self.chars_deleted > 0
    }
}
