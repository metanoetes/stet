import type { L1TimelinePoint } from "../core/events/replay";
import type { BurstDto } from "../storage/port";

export type ScrubberZoom = "l1" | "l2";

export interface ScrubberProps {
  zoom: ScrubberZoom;
  onZoomChange: (zoom: ScrubberZoom) => void;
  points: readonly L1TimelinePoint[];
  bursts: readonly BurstDto[];
  /** Currently replayed `tx_id`, or `null` when editing at the live frontier. */
  replayTxId: number | null;
  onSelectTx: (txId: number | null) => void;
}

const MAX_RENDERED_L1_CHIPS = 200;

export function Scrubber({ zoom, onZoomChange, points, bursts, replayTxId, onSelectTx }: ScrubberProps) {
  const frontierSliderVal = points.length + 1;
  const activePointIdx = replayTxId === null ? -1 : points.findIndex((p) => p.txId === replayTxId);
  const sliderValue =
    replayTxId === null
      ? frontierSliderVal
      : activePointIdx >= 0
        ? activePointIdx + 1
        : Math.max(1, points.filter((p) => p.txId <= replayTxId).length);

  const visiblePoints =
    points.length <= MAX_RENDERED_L1_CHIPS ? points : points.slice(points.length - MAX_RENDERED_L1_CHIPS);

  return (
    <footer className="scrubber" data-testid="scrubber" aria-label="Timeline scrubber">
      <div className="scrubber-bar">
        <div className="scrubber-zoom" role="group" aria-label="Timeline zoom">
          <button
            type="button"
            data-testid="zoom-l1"
            className={zoom === "l1" ? "is-active" : ""}
            aria-pressed={zoom === "l1"}
            onClick={() => onZoomChange("l1")}
          >
            Keystrokes (L1)
          </button>
          <button
            type="button"
            data-testid="zoom-l2"
            className={zoom === "l2" ? "is-active" : ""}
            aria-pressed={zoom === "l2"}
            onClick={() => onZoomChange("l2")}
          >
            Bursts (L2)
          </button>
        </div>

        <span className="scrubber-readout" data-testid="replay-indicator">
          {replayTxId === null ? "Live frontier" : `Read-only replay · tx #${replayTxId}`}
        </span>

        <button
          type="button"
          className="scrubber-frontier"
          data-testid="return-frontier"
          disabled={replayTxId === null}
          onClick={() => onSelectTx(null)}
        >
          Return to frontier
        </button>
      </div>

      {zoom === "l1" ? (
        <div className="scrubber-track" data-testid="track-l1">
          <input
            type="range"
            className="scrubber-slider"
            data-testid="scrubber-slider"
            aria-label="Scrub keystrokes"
            min={1}
            max={Math.max(1, frontierSliderVal)}
            value={Math.min(sliderValue, Math.max(1, frontierSliderVal))}
            disabled={points.length === 0}
            onChange={(e) => {
              const idx = Number(e.target.value);
              if (idx >= frontierSliderVal || points.length === 0) {
                onSelectTx(null);
              } else {
                const target = points[idx - 1];
                if (target) onSelectTx(target.txId);
              }
            }}
          />
          <div className="scrubber-points" role="list" aria-label="Layer 1 keystrokes">
            {visiblePoints.map((p) => {
              const selected = replayTxId === p.txId;
              return (
                <button
                  key={p.txId}
                  type="button"
                  role="listitem"
                  data-testid={`keystroke-${p.txId}`}
                  data-tx-id={p.txId}
                  data-op-type={p.opType}
                  aria-pressed={selected}
                  className={`scrubber-chip${selected ? " is-selected" : ""}`}
                  onClick={() => onSelectTx(p.txId)}
                  title={`tx #${p.txId}: ${p.opType} (+${p.charsIns} / -${p.charsDel})`}
                >
                  #{p.txId} {p.opType}
                </button>
              );
            })}
          </div>
        </div>
      ) : (
        <div className="scrubber-track" data-testid="track-l2">
          {bursts.length === 0 ? (
            <span className="scrubber-empty" data-testid="scrubber-empty-l2">
              No closed bursts yet
            </span>
          ) : (
            <div className="scrubber-points" role="list" aria-label="Layer 2 bursts">
              {bursts.map((b) => {
                const selected = replayTxId === b.txLast;
                return (
                  <button
                    key={b.burstId}
                    type="button"
                    role="listitem"
                    data-testid={`burst-${b.burstId}`}
                    data-tx-first={b.txFirst}
                    data-tx-last={b.txLast}
                    data-close-reason={b.closeReason}
                    data-high-friction={b.highFriction ? "true" : "false"}
                    aria-pressed={selected}
                    aria-label={
                      b.highFriction
                        ? `Burst ${b.txFirst} to ${b.txLast}, ${b.closeReason}, high friction`
                        : `Burst ${b.txFirst} to ${b.txLast}, ${b.closeReason}`
                    }
                    className={`scrubber-chip scrubber-burst${b.highFriction ? " is-high-friction" : ""}${selected ? " is-selected" : ""}`}
                    onClick={() => onSelectTx(b.txLast)}
                  >
                    <span className="burst-range">
                      #{b.txFirst}–{b.txLast} · {b.closeReason}
                    </span>
                    {b.highFriction ? (
                      <span className="friction-flag" data-testid={`friction-flag-${b.burstId}`}>
                        High friction
                      </span>
                    ) : null}
                  </button>
                );
              })}
            </div>
          )}
        </div>
      )}
    </footer>
  );
}
