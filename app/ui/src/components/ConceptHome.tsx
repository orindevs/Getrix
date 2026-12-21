import { useEffect, useMemo, useRef, useState } from "react";
import { formatBytes, formatSpeed } from "../lib/format";
import { useStore } from "../lib/store";
import { useEasedNumber } from "../lib/useEasedNumber";
import { Button } from "./Button";
import { fileKind } from "./FileTypeIcon";
import { GaugeIcon, LayersIcon, PlusIcon } from "./icons";

/**
 * Desktop concept home header (charcoal / ember-amber glass): greeting,
 * three real-data stat cards and the Recent Downloads heading. Every
 * number comes from the live download snapshot + the sampled free space
 * of the default save folder — nothing here is illustrative.
 * Storage is honest about what the backend knows: bytes already on disk
 * for the listed downloads, against their known total size (the backend
 * exposes free space, not total disk capacity).
 */

export interface ConceptStats {
  /** Combined active speed; null when any active speed / rows unknown. */
  speed: number | null;
  active: number;
  totalCount: number;
  /** Bytes downloaded across listed downloads. */
  stored: number;
  /** Sum of known total sizes; null when no size is known. */
  storedTotal: number | null;
  /** stored / storedTotal, clamped; null when total unknown. */
  storedPct: number | null;
  diskFree: number | null;
  incomplete: boolean;
}

export function useConceptStats(): ConceptStats {
  const downloads = useStore((s) => s.downloads);
  const total = useStore((s) => s.total);
  const diskFree = useStore((s) => s.diskFreeBytes);
  return useMemo(() => {
    let speed = 0;
    let speedUnknown = total > downloads.length;
    let active = 0;
    let stored = 0;
    let storedTotal = 0;
    let anySize = false;
    for (const d of downloads) {
      stored += Math.max(0, d.downloaded);
      if (d.size !== null && d.size > 0) { storedTotal += d.size; anySize = true; }
      if (d.state === "downloading" || d.state === "probing" || d.state === "merging" || d.state === "verifying") {
        active += 1;
        if (d.speedBps === null) speedUnknown = true;
        else speed += d.speedBps;
      }
    }
    return {
      speed: speedUnknown ? null : speed,
      active,
      totalCount: total,
      stored,
      storedTotal: anySize ? storedTotal : null,
      storedPct: anySize && storedTotal > 0 ? Math.min(1, stored / storedTotal) : null,
      diskFree,
      incomplete: total > downloads.length,
    };
  }, [downloads, total, diskFree]);
}

/** Amber progress ring (concept: 48px, 4px stroke). pct null = unknown. */
export function ProgressRing({ pct, size = 48, label }: { pct: number | null; size?: number; label?: string }) {
  const r = (size - 5) / 2;
  const c = 2 * Math.PI * r;
  const shown = pct === null ? null : Math.round(Math.min(1, Math.max(0, pct)) * 100);
  return (
    <span className="concept-ring" style={{ width: size, height: size }} role="img"
      aria-label={label ?? (shown === null ? "Progress unknown" : `${shown}%`)}>
      <svg width={size} height={size} viewBox={`0 0 ${size} ${size}`} aria-hidden="true">
        <circle className="concept-ring-track" cx={size / 2} cy={size / 2} r={r} />
        {pct !== null ? (
          <circle className="concept-ring-fill" cx={size / 2} cy={size / 2} r={r}
            strokeDasharray={c} strokeDashoffset={c * (1 - Math.min(1, Math.max(0, pct)))} />
        ) : null}
      </svg>
      <span className="concept-ring-text">{shown === null ? "—" : `${shown}%`}</span>
    </span>
  );
}

function splitUnit(s: string): [string, string] {
  const i = s.indexOf(" ");
  return i < 0 ? [s, ""] : [s.slice(0, i), s.slice(i + 1)];
}

function greeting(hour: number): string {
  if (hour < 5) return "Good evening";
  if (hour < 12) return "Good morning";
  if (hour < 18) return "Good afternoon";
  return "Good evening";
}

/** Sparkline of real sampled speeds (1s samples, last ~28s). */
function SpeedSpark({ speed }: { speed: number | null }) {
  const [samples, setSamples] = useState<number[]>([]);
  const speedRef = useRef(speed);
  speedRef.current = speed;
  useEffect(() => {
    const tick = () => setSamples((cur) => [...cur.slice(-27), speedRef.current ?? 0]);
    tick();
    const id = window.setInterval(tick, 1000);
    return () => window.clearInterval(id);
  }, []);
  const max = Math.max(1, ...samples);
  const pts = samples.length > 1
    ? samples.map((v, i) => `${(i / (samples.length - 1)) * 100},${26 - (v / max) * 22}`).join(" ")
    : "0,26 100,26";
  return (
    <svg className="concept-spark" viewBox="0 0 100 28" preserveAspectRatio="none" aria-hidden="true">
      <polyline points={pts} fill="none" strokeWidth="1.6" vectorEffect="non-scaling-stroke" />
    </svg>
  );
}

export function ConceptHome({ filtered }: { filtered: boolean }) {
  const stats = useConceptStats();
  const downloads = useStore((s) => s.downloads);
  const openAdd = useStore((s) => s.openAdd);
  const clipboardUrl = useStore((s) => s.clipboardUrl);
  const setSidebarFilter = useStore((s) => s.setSidebarFilter);
  const setSearchQuery = useStore((s) => s.setSearchQuery);
  const easedSpeed = useEasedNumber(stats.speed);
  const [speedNum, speedUnit] = splitUnit(formatSpeed(easedSpeed));
  const [storedNum, storedUnit] = splitUnit(formatBytes(stats.stored));
  const activeKinds = downloads
    .filter((d) => d.state === "downloading" || d.state === "probing" || d.state === "merging" || d.state === "verifying")
    .slice(0, 5)
    .map((d) => fileKind(d.filename ?? d.name, d.source));
  const now = new Date();

  return (
    <section className="concept-home" aria-label="Downloads overview">
      <div className="concept-greet-row">
        <div className="concept-greet">
          <h1>{greeting(now.getHours())}</h1>
          <p>
            {stats.active > 0
              ? `${stats.active} download${stats.active === 1 ? "" : "s"} in progress — here's what's downloading today.`
              : "Here's what's downloading today."}
          </p>
        </div>
        <div className="concept-greet-actions">
          <Button variant="primary" onClick={() => openAdd(clipboardUrl ?? undefined, { deferProbe: Boolean(clipboardUrl) })}>
            <PlusIcon width={16} height={16} /> New Download
          </Button>
        </div>
      </div>

      <div className="concept-stats">
        <article className="concept-card" aria-label="Download speed">
          <span className="concept-card-icon"><GaugeIcon /></span>
          <span className="concept-card-label">Download Speed</span>
          <span className="concept-card-value">{speedNum}{speedUnit ? <span className="concept-card-unit">{speedUnit}</span> : null}</span>
          <SpeedSpark speed={stats.speed} />
        </article>
        <article className="concept-card" aria-label="Storage used by downloads">
          <span className="concept-card-icon">
            <svg aria-hidden="true" viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
              <ellipse cx="12" cy="5.5" rx="7.5" ry="2.8" /><path d="M4.5 5.5v13c0 1.5 3.4 2.8 7.5 2.8s7.5-1.3 7.5-2.8v-13" /><path d="M4.5 12c0 1.5 3.4 2.8 7.5 2.8s7.5-1.3 7.5-2.8" />
            </svg>
          </span>
          <span className="concept-card-label">Storage Used</span>
          <span className="concept-card-value">{storedNum}{storedUnit ? <span className="concept-card-unit">{storedUnit}</span> : null}</span>
          <span className="concept-card-sub">
            {stats.storedTotal !== null
              ? `of ${formatBytes(stats.storedTotal)} total download size`
              : "downloaded so far"}
            {stats.diskFree !== null ? ` · ${formatBytes(stats.diskFree)} free` : ""}
          </span>
          <span className="concept-meter" aria-hidden="true">
            <span style={{ transform: `scaleX(${stats.storedPct ?? 0})` }} />
          </span>
          {stats.storedPct !== null ? <span className="concept-meter-pct">{Math.round(stats.storedPct * 100)}%</span> : null}
        </article>
        <article className="concept-card" aria-label="Active downloads">
          <span className="concept-card-icon"><LayersIcon /></span>
          <span className="concept-card-label">Active Downloads</span>
          <span className="concept-card-value">{stats.active}</span>
          <span className="concept-card-sub">of {stats.totalCount} total{stats.incomplete ? " (loaded portion)" : ""}</span>
          <span className="concept-kind-dots" aria-hidden="true">
            {activeKinds.length > 0
              ? activeKinds.map((k, i) => <span key={i} className="concept-kind-dot" data-kind={k} />)
              : <span className="concept-kind-dot is-idle" />}
          </span>
        </article>
      </div>

      <div className="concept-recent-head">
        <h2>{filtered ? "Downloads" : "Recent Downloads"}</h2>
        {filtered ? (
          <button type="button" className="concept-view-all"
            onClick={() => { setSidebarFilter({ kind: "all" }); setSearchQuery(""); }}>
            View all <span aria-hidden="true">→</span>
          </button>
        ) : null}
      </div>
    </section>
  );
}
