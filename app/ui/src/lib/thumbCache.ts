// Thumbnail cache (audit findings 24 + UI low): keys are hashes of
// the query-stripped source URL / name — never the signed URL
// itself — and only unsigned https public thumbnails are stored.
// The legacy "getrix-thumbs" map (full signed URLs as keys and
// values, surviving history clear) is purged on first use.
import { persistableThumbnailUrl, safeThumbnailUrl } from "./urlPrivacy";

const KEY = "getrix-thumbs-v2";
const LEGACY_KEY = "getrix-thumbs";
const MAX_ENTRIES = 100;
const MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000;

type Entry = { u: string; t: number };
type CacheMap = Record<string, Entry>;

function hashKey(raw: string): string {
  // FNV-1a; identity only, not a security boundary.
  let h = 0x811c9dc5;
  for (let i = 0; i < raw.length; i++) {
    h ^= raw.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return (h >>> 0).toString(36);
}

function sourceKey(url: string): string {
  try {
    const u = new URL(url);
    return `u:${hashKey(`${u.origin}${u.pathname}`)}`;
  } catch {
    return `u:${hashKey(url.split(/[?#]/)[0] ?? url)}`;
  }
}

function load(): CacheMap {
  try {
    localStorage.removeItem(LEGACY_KEY);
    const parsed: unknown = JSON.parse(localStorage.getItem(KEY) ?? "{}");
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const now = Date.now();
    const out: CacheMap = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      const e = v as Partial<Entry> | null;
      if (e && typeof e.u === "string" && typeof e.t === "number" &&
          now - e.t < MAX_AGE_MS && persistableThumbnailUrl(e.u)) {
        out[k] = { u: e.u, t: e.t };
      }
    }
    return out;
  } catch {
    return {};
  }
}

function store(map: CacheMap): void {
  try {
    const entries = Object.entries(map).sort((a, b) => b[1].t - a[1].t);
    localStorage.setItem(KEY, JSON.stringify(Object.fromEntries(entries.slice(0, MAX_ENTRIES))));
  } catch { /* private mode / quota */ }
}

export function cachedThumbnail(url?: string | null, name?: string | null): string | null {
  const map = load();
  if (url && map[sourceKey(url)]) return safeThumbnailUrl(map[sourceKey(url)]!.u);
  if (name && map[`n:${hashKey(name)}`]) return safeThumbnailUrl(map[`n:${hashKey(name)}`]!.u);
  return null;
}

export function saveThumbnail(
  url: string | null | undefined,
  thumb: string | null | undefined,
  name?: string | null,
): void {
  const safe = persistableThumbnailUrl(thumb);
  if (!safe) return; // signed/data/private thumbs stay in memory only
  const map = load();
  const entry = { u: safe, t: Date.now() };
  if (url) map[sourceKey(url)] = entry;
  if (name) map[`n:${hashKey(name)}`] = entry;
  store(map);
}

/** History clear must also drop cached thumbnails + dismissed links. */
export function clearThumbnailCache(): void {
  try {
    localStorage.removeItem(KEY);
    localStorage.removeItem(LEGACY_KEY);
    localStorage.removeItem("getrix-clip-dismissed");
  } catch { /* ignore */ }
}

/** Hash-only record of a dismissed clipboard link (never the URL). */
export function dismissedLinkHash(raw: string | null): string | null {
  return raw ? hashKey(raw) : null;
}
