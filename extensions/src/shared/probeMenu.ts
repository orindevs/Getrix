// Probe → format-menu rows for the in-page pill and corner tab
// (docs/05 §11.5). Pure functions so the layout logic is unit-testable
// without a DOM: the content script only renders what this returns.

import { formatBytes } from "./filters";

export interface ProbeFormat {
  format_id?: string;
  ext?: string;
  width?: number;
  height?: number;
  filesize?: number;
  vcodec?: string;
  acodec?: string;
  abr?: number;
  tbr?: number;
}

export interface ProbeInfo {
  title?: string;
  extractor?: string;
  formats?: ProbeFormat[];
}

export interface MenuRow {
  /** Preset understood by the app's `preset_selector` (or "more"). */
  preset: string;
  label: string;
  /** Right-aligned hint: size, bitrate or format count. */
  hint?: string;
}

function sizeHint(n?: number): string | undefined {
  return n && n > 0 ? formatBytes(n) : undefined;
}

function abrHint(formats: ProbeFormat[]): string | undefined {
  let best = 0;
  for (const f of formats) {
    if (f.vcodec === "none" || (f.height ?? 0) === 0) best = Math.max(best, f.abr ?? 0);
  }
  return best > 0 ? `${Math.round(best)} kbps` : undefined;
}

/**
 * Builds the menu shown after a live yt-dlp probe. Row set adapts to
 * what the probe actually offers; with no probe (or a flat playlist
 * without formats) it falls back to the fixed preset list so the menu
 * is never empty.
 */
export function buildMenuRows(probe: ProbeInfo | null): MenuRow[] {
  const formats = probe?.formats ?? [];
  const video = formats.filter((f) => (f.height ?? 0) > 0 && f.vcodec !== "none");
  const hasAudio = formats.some(
    (f) => f.vcodec === "none" || ((f.height ?? 0) === 0 && f.acodec !== "none"),
  );
  const maxH = video.reduce((m, f) => Math.max(m, f.height ?? 0), 0);
  const bestSize = formats.reduce((m, f) => Math.max(m, f.filesize ?? 0), 0);

  if (formats.length === 0) {
    // No probe yet (or a flat playlist): offer the fixed presets; the
    // "more" row still opens the picker, which probes by itself.
    return [
      { preset: "best", label: "Best available" },
      { preset: "1080p", label: "1080p" },
      { preset: "720p", label: "720p" },
      { preset: "audio", label: "Audio only" },
      { preset: "more", label: "More formats…" },
    ];
  }
  if (maxH === 0) {
    // Audio-only source: video rows would fail their selectors.
    const rows: MenuRow[] = [
      { preset: "best", label: "Best available", hint: sizeHint(bestSize) },
    ];
    if (hasAudio) {
      rows.push({ preset: "audio", label: "Audio only", hint: abrHint(formats) });
    }
    rows.push({ preset: "more", label: "More formats…", hint: String(formats.length) });
    return rows;
  }

  const sizeFor = (cap: number): string | undefined => {
    let m = 0;
    for (const f of video) {
      if ((f.height ?? 0) <= cap) m = Math.max(m, f.filesize ?? 0);
    }
    return sizeHint(m);
  };

  const rows: MenuRow[] = [
    { preset: "best", label: "Best available", hint: sizeHint(bestSize) },
  ];
  if (maxH >= 1080) {
    rows.push({ preset: "1080p", label: "1080p", hint: sizeFor(1080) });
  }
  if (maxH >= 720) {
    rows.push({ preset: "720p", label: `${Math.min(maxH, 720)}p`, hint: sizeFor(720) });
  } else if (maxH >= 480) {
    // Sub-720 sources: the 720p selector still picks the best ≤720p.
    rows.push({ preset: "720p", label: `${maxH}p`, hint: sizeFor(maxH) });
  }
  if (hasAudio) {
    rows.push({ preset: "audio", label: "Audio only", hint: abrHint(formats) });
  }
  rows.push({ preset: "more", label: "More formats…", hint: String(formats.length) });
  return rows;
}
