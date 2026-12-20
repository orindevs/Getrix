import { useEffect, useMemo, useRef } from "react";
import { formatBytes } from "../lib/format";
import type { SegmentRow } from "../lib/types";

/**
 * Signature component (docs/08 §4.2): persisted segment lanes, not a live connection count.
 * Bands animate in on open (lane-in 600ms); a brand-new lane (a split)
 * draws the orange pin at the split offset after 480ms, then grows.
 */
export function SegmentLanes({ segments, totalSize, large = false }: { segments: SegmentRow[]; totalSize: number | null; large?: boolean }) {
  const prevIdx = useRef<Set<number>>(new Set());
  const mounted = useRef(false);

  const lanes = useMemo(() => [...segments].sort((a, b) => a.start - b.start), [segments]);
  const newIdx = useMemo(() => {
    const fresh = new Set<number>();
    if (mounted.current) {
      for (const l of lanes) if (!prevIdx.current.has(l.idx)) fresh.add(l.idx);
    }
    return fresh;
  }, [lanes]);

  useEffect(() => {
    prevIdx.current = new Set(lanes.map((l) => l.idx));
    mounted.current = true;
  }, [lanes]);

  const total = totalSize ?? lanes.reduce((mx, l) => Math.max(mx, l.end), 0);
  const splits = lanes.filter((l) => l.start > 0).map((l) => l.start);

  return (
    <div>
      <div className={large ? "lanes lanes-lg" : "lanes"} role="img" aria-label={`Segment lanes: ${lanes.length} lanes`}>
        {lanes.map((l) => {
          const len = Math.max(1, l.end - l.start);
          const frac = Math.min(1, Math.max(0, l.downloaded / len));
          const isNew = newIdx.has(l.idx);
          return (
            <div className="lane" key={l.idx}>
              <span className="lane-idx">{l.idx}</span>
              <div className="lane-track">
                <div
                  className={`lane-band ${isNew ? "is-new" : ""} ${frac >= 1 ? "is-done" : ""}`}
                  style={{ transform: `scaleX(${frac})` }}
                />
                {isNew && total > 0 ? (
                  <span className="lane-pin" style={{ left: `${(l.start / total) * 100}%` }} aria-hidden="true" />
                ) : null}
              </div>
              <span className="lane-meta">{Math.round(frac * 100)}%</span>
            </div>
          );
        })}
      </div>
      <div className="lanes-foot">
        <span>0</span>
        <span>{splits.map((s) => formatBytes(s)).join(", ")}</span>
        <span>{formatBytes(total)}</span>
      </div>
    </div>
  );
}
