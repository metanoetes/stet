//! Deterministic Layer 2 burst analyzer (`docs/TRACE_SCHEMA.md` §5).
//!
//! This module fuses ordered L0 pulse events with Layer 1 text diffs and
//! returns immutable `stet.burst.v1` [`DiffSnapshot`]s. It is a pure function
//! of ordered inputs, stored [`BurstThresholds`], and (for closing a trailing
//! idle burst) a `now_hw_us`: no model, network, random source, or observer
//! clock is on this path. `burst_id` is assigned by the store after the
//! deterministic result, so snapshots from this module are **drafts** with
//! `burst_id: None`; call [`DiffSnapshot::with_burst_id`] before persisting.
//!
//! # Feeding the analyzer
//!
//! Interleave the L0 and L1 records into one ordered `&[BurstEvent]`. Each
//! event carries `post_id`, the optional persistent `node_id`, the optional
//! `tx_id`, `hw_ts_us`, and any of the L0 [`L0Event`], the L1 [`L1Edit`] diff,
//! or [`StructuralSignals`]. A single fused event may carry several of those
//! (for example an `ai_resolution` that also deleted more than
//! `big_delete_chars` scalars), which is what the closing precedence resolves.
//!
//! For a full pass call [`analyze`] with the current observer time as
//! `now_hw_us`; it also closes the trailing open burst when that clock is more
//! than `pause_us` after the burst's last event. For a live worker keep a
//! [`BurstAnalyzer`], call [`BurstAnalyzer::push`] per freshly ordered event,
//! and call [`BurstAnalyzer::flush`] as time advances. Both paths emit the same
//! ordered snapshots for the same ordered input.
//!
//! ```
//! use stet_vault::burst::{
//!     analyze, BurstEvent, BurstThresholds, CloseReason, L1Edit, StructuralSignals,
//! };
//!
//! let edit = |ts, text: &str| BurstEvent {
//!     post_id: "p_1".into(),
//!     node_id: Some("n_1".into()),
//!     tx_id: Some(1),
//!     hw_ts_us: ts,
//!     pulse: None,
//!     edit: Some(L1Edit { inserted: text.into(), deleted: String::new() }),
//!     signals: StructuralSignals::default(),
//! };
//! let events = vec![edit(1_000, "hi"), edit(2_000, " there")];
//! let snapshots = analyze(&events, &BurstThresholds::default(), 2_000);
//! assert!(snapshots.is_empty(), "still within the pause window");
//! ```

mod analyzer;
mod types;

pub use analyzer::{analyze, BurstAnalyzer};
pub use types::{
    BurstEvent, BurstThresholdError, BurstThresholds, CloseReason, DiffSnapshot, L0Event, L0Kind,
    L0Payload, L1Edit, ModifierState, StructuralSignals, Summary, DEFAULT_BIG_DELETE_CHARS,
    DEFAULT_HIGH_FRICTION_DEL_INS_RATIO, DEFAULT_HIGH_FRICTION_MIN_CHARS_INSERTED,
    DEFAULT_HIGH_FRICTION_OSCILLATIONS, DEFAULT_HIGH_FRICTION_REWRITE_COUNT,
    DEFAULT_HIGH_FRICTION_RHYTHM_BREAKS, DEFAULT_HIGH_FRICTION_STALL_GAPS, DEFAULT_PAUSE_US,
    DEFAULT_REWRITE_WINDOW_US, DEFAULT_RHYTHM_BREAK_FACTOR, DEFAULT_RHYTHM_BREAK_FLOOR_US,
    DEFAULT_STALL_GAP_US, PAUSE_US_MAX, PAUSE_US_MIN, SNAPSHOT_SCHEMA,
};
