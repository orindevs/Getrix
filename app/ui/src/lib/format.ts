// Measurement formatting: Geist Mono + tabular numerals (docs/08 §1.5).

const UNITS = ["B", "KB", "MB", "GB", "TB", "PB"] as const;

export function formatBytes(n: number | null | undefined): string {
  if (n === null || n === undefined || Number.isNaN(n)) return "—";
  if (n < 0) return "—";
  if (n < 1024) return `${n} B`;
  let v = n;
  let u = 0;
  while (v >= 1024 && u < UNITS.length - 1) {
    v /= 1024;
    u += 1;
  }
  const digits = v >= 100 ? 0 : v >= 10 ? 1 : 2;
  return `${v.toFixed(digits)} ${UNITS[u]}`;
}

export function formatSpeed(bps: number | null | undefined): string {
  if (bps === null || bps === undefined || !Number.isFinite(bps) || bps < 0) return "—";
  if (bps === 0) return "0 B/s";
  return `${formatBytes(Math.round(bps))}/s`;
}

/** "03:12", "1:02:03", or "—" when unknown. */
export function formatEta(seconds: number | null | undefined): string {
  if (seconds === null || seconds === undefined || !Number.isFinite(seconds)) return "—";
  const s = Math.max(0, Math.round(seconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  const mm = String(m).padStart(2, "0");
  const ss = String(sec).padStart(2, "0");
  return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`;
}

export function clockTime(ms: number): string {
  const d = new Date(ms);
  const p = (x: number) => String(x).padStart(2, "0");
  return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

/** Display text for a possibly-absent field: never "undefined" or blank. */
export function orDash(value: string | number | null | undefined): string {
  if (value === null || value === undefined) return "—";
  if (typeof value === "number" && !Number.isFinite(value)) return "—";
  const text = String(value).trim();
  return text === "" ? "—" : text;
}

export function dateTime(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms)) return "—";
  const d = new Date(ms);
  const p = (x: number) => String(x).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** Parse "500mb", "1.5gb", "1024" into bytes (search query language). */
export function parseSizeInput(s: string): number | null {
  const m = /^([0-9]*\.?[0-9]+)\s*([kmgt]?i?b?)?$/i.exec(s.trim());
  if (!m) return null;
  const v = parseFloat(m[1] ?? "");
  if (Number.isNaN(v)) return null;
  const unit = (m[2] ?? "").toLowerCase();
  const mult = unit.startsWith("t") ? 1024 ** 4
    : unit.startsWith("g") ? 1024 ** 3
    : unit.startsWith("m") ? 1024 ** 2
    : unit.startsWith("k") ? 1024
    : 1;
  return Math.round(v * mult);
}

/** Filename-ish label from a URL when the row has no filename yet. */
export function nameFromUrl(url: string): string {
  try {
    const u = new URL(url);
    const parts = u.pathname.split("/").filter(Boolean);
    const last = parts[parts.length - 1];
    if (last) return decodeURIComponent(last);
    return u.hostname;
  } catch {
    return url;
  }
}

export function hostOf(url: string): string {
  try {
    return new URL(url).hostname;
  } catch {
    return "";
  }
}

export function plural(n: number, one: string, many?: string): string {
  return n === 1 ? one : (many ?? `${one}s`);
}
