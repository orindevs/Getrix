// Extension settings: chrome.storage.local with typed defaults and a
// change subscription so background/popup/options stay in sync
// (docs/05 section 8).

import { onStorageChanged, storageGet, storageSet } from "./platform";

export type PillCorner = "top-right" | "top-left" | "bottom-right" | "bottom-left";
export type SiteMode = "takeover" | "bypass";
/** What the toolbar badge shows (docs/05 §5, A1). */
export type BadgeMode = "off" | "media" | "active" | "both";

export interface ExtensionSettings {
  takeoverEnabled: boolean;
  /** Forward site cookies with takeover/manual sends (needs permission). */
  sendCookies: boolean;
  sendUserAgent: boolean;
  /** Skip takeover for downloads smaller than this (0 = all). */
  minSizeBytes: number;
  /** Extensions (no dot, lower-case) never taken over, e.g. ["torrent"]. */
  denyExtensions: string[];
  siteOverrides: Record<string, SiteMode>;
  pillEnabled: boolean;
  pillCorner: PillCorner;
  pillMinDurationSec: number;
  mediaDetectEnabled: boolean;
  /** Opt-in: live-probe media-signalling pages automatically to
   *  decide whether to show the corner tab (finding 16). Off by
   *  default — the app then only fetches a page after a pill click,
   *  a menu action, or for bundled allowlisted sites. */
  autoProbeEnabled: boolean;
  badgeMode: BadgeMode;
  /** Hosts where the in-page pill never renders (takeover unaffected). */
  pillOffHosts: string[];
  notifyOnTakeoverFailure: boolean;
  onboarded: boolean;
  /** BCP-47-ish code synced from Getrix ui_language; "" = follow system/en. */
  language: string;
}

export const DEFAULT_SETTINGS: ExtensionSettings = {
  takeoverEnabled: true,
  sendCookies: false,
  sendUserAgent: true,
  minSizeBytes: 0,
  denyExtensions: [],
  siteOverrides: {},
  pillEnabled: true,
  pillCorner: "top-right",
  pillMinDurationSec: 0,
  mediaDetectEnabled: true,
  autoProbeEnabled: false,
  badgeMode: "media",
  pillOffHosts: [],
  notifyOnTakeoverFailure: true,
  onboarded: false,
  language: "en",
};

const KEY = "getrix.settings";
let cache: ExtensionSettings | null = null;
const listeners = new Set<(s: ExtensionSettings) => void>();

const BOOL_KEYS = [
  "takeoverEnabled", "sendCookies", "sendUserAgent", "pillEnabled",
  "mediaDetectEnabled", "autoProbeEnabled", "notifyOnTakeoverFailure", "onboarded",
] as const;
const PILL_CORNERS = ["top-right", "top-left", "bottom-right", "bottom-left"];
const BADGE_MODES = ["off", "media", "active", "both"];

/**
 * Validates/coerces stored settings (C-18): corrupt or legacy values
 * (siteOverrides:null, denyExtensions:"zip", pillOffHosts:"x") fall
 * back to defaults field-by-field instead of crashing takeover or
 * turning includes() into a substring match.
 */
export function normalizeSettings(raw: unknown): ExtensionSettings {
  const out: ExtensionSettings = { ...DEFAULT_SETTINGS, siteOverrides: {}, denyExtensions: [], pillOffHosts: [] };
  if (!raw || typeof raw !== "object") return out;
  const r = raw as Record<string, unknown>;
  for (const k of BOOL_KEYS) if (typeof r[k] === "boolean") out[k] = r[k] as boolean;
  for (const k of ["minSizeBytes", "pillMinDurationSec"] as const) {
    const v = r[k];
    if (typeof v === "number" && Number.isFinite(v) && v >= 0) out[k] = v;
  }
  const strList = (v: unknown): string[] | null =>
    Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : null;
  out.denyExtensions = (strList(r.denyExtensions) ?? []).map((x) => x.replace(/^\./, "").toLowerCase().split(".").pop() ?? "").filter(Boolean);
  out.pillOffHosts = (strList(r.pillOffHosts) ?? []).map((x) => x.toLowerCase()).filter(Boolean);
  if (r.siteOverrides && typeof r.siteOverrides === "object" && !Array.isArray(r.siteOverrides)) {
    for (const [host, mode] of Object.entries(r.siteOverrides as Record<string, unknown>)) {
      if (mode === "takeover" || mode === "bypass") out.siteOverrides[host.toLowerCase()] = mode;
    }
  }
  if (typeof r.pillCorner === "string" && PILL_CORNERS.includes(r.pillCorner)) out.pillCorner = r.pillCorner as PillCorner;
  if (typeof r.badgeMode === "string" && BADGE_MODES.includes(r.badgeMode)) out.badgeMode = r.badgeMode as BadgeMode;
  else if (r.mediaBadgeEnabled === false) out.badgeMode = "off"; // v1 -> v2 legacy
  if (typeof r.language === "string" && r.language) out.language = r.language;
  return out;
}

export function currentSettings(): ExtensionSettings {
  return cache ?? DEFAULT_SETTINGS;
}

export async function loadSettings(): Promise<ExtensionSettings> {
  const stored = await storageGet<unknown>(KEY);
  cache = normalizeSettings(stored);
  return cache;
}

/**
 * Read-merge-write (C-18): re-reads storage so concurrent contexts
 * (popup toggle vs background language sync) cannot clobber each
 * other with a stale whole-object cache.
 */
export async function saveSettings(
  patch: Partial<ExtensionSettings>,
): Promise<ExtensionSettings> {
  const stored = await storageGet<unknown>(KEY).catch(() => undefined);
  const base = stored !== undefined ? normalizeSettings(stored) : (cache ?? DEFAULT_SETTINGS);
  const next = normalizeSettings({ ...base, ...patch });
  cache = next;
  await storageSet({ [KEY]: next });
  return next;
}

export function onSettingsChanged(
  cb: (s: ExtensionSettings) => void,
): () => void {
  listeners.add(cb);
  return () => listeners.delete(cb);
}

let wired = false;
export function wireSettingsListener(): void {
  if (wired) return;
  wired = true;
  onStorageChanged((changes) => {
    const change = changes[KEY];
    if (change && change.newValue) {
      cache = normalizeSettings(change.newValue);
      for (const cb of listeners) {
        try {
          cb(cache);
        } catch {
          /* isolated */
        }
      }
    }
  });
}
