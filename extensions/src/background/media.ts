// Media detection (docs/05 section 5): webRequest responses plus
// content-script reports, grouped by tab, surfaced as the action
// badge count and the picker's media list.

import { api, setBadge } from "../shared/platform";
import { currentSettings } from "../shared/settings";
import { mediaKindFromMime } from "../shared/filters";
import type { MediaItem } from "../shared/types";
import { isSendablePageUrl, MAX_URL_LEN } from "../shared/urlSafety";

const byTab = new Map<number, Map<string, MediaItem>>();
// Registry bounds (audit low): a hostile page must not grow this
// without limit via media-found spam or thousands of responses.
const MAX_TABS = 100;
const MAX_PER_TAB = 200;
const MAX_TOTAL = 2000;
const KINDS = new Set(["video", "audio", "stream", "file"]);

/** Large octet-stream responses count as probable files (spec §5). */
const LARGE_FILE_BYTES = 10 * 1024 * 1024;

export function registerMedia(item: MediaItem): void {
  if (!currentSettings().mediaDetectEnabled) return;
  if (!item || typeof item.url !== "string" || item.url.length > MAX_URL_LEN) return;
  if (!Number.isInteger(item.tabId) || item.tabId < 0) return;
  if (!KINDS.has(item.kind)) return;
  // Page-derived: http/https public, or private only same-site
  // with the embedding page (finding 19).
  if (!isSendablePageUrl(item.url, item.pageUrl || undefined)) return;
  const clean: MediaItem = {
    url: item.url,
    kind: item.kind,
    mime: typeof item.mime === "string" ? item.mime.slice(0, 128) : undefined,
    size:
      typeof item.size === "number" && Number.isFinite(item.size) && item.size >= 0
        ? item.size
        : undefined,
    pageUrl: typeof item.pageUrl === "string" ? item.pageUrl.slice(0, MAX_URL_LEN) : "",
    tabId: item.tabId,
    title: typeof item.title === "string" ? item.title.slice(0, 200) : undefined,
  };
  let tab = byTab.get(clean.tabId);
  if (!tab) {
    if (byTab.size >= MAX_TABS) {
      const oldest = byTab.keys().next().value;
      if (oldest !== undefined) byTab.delete(oldest);
    }
    tab = new Map();
    byTab.set(clean.tabId, tab);
  }
  if (!tab.has(clean.url)) {
    while (tab.size >= MAX_PER_TAB) {
      const oldest = tab.keys().next().value;
      if (oldest === undefined) break;
      tab.delete(oldest);
    }
    while (mediaTotal() >= MAX_TOTAL) {
      const firstTab = byTab.values().next().value as Map<string, MediaItem> | undefined;
      const oldest = firstTab?.keys().next().value;
      if (!firstTab || oldest === undefined) break;
      firstTab.delete(oldest);
    }
  }
  const existing = tab.get(clean.url);
  tab.set(clean.url, { ...existing, ...clean });
  updateBadge(clean.tabId);
}

export function mediaForTab(tabId: number): MediaItem[] {
  return [...(byTab.get(tabId)?.values() ?? [])].sort((a, b) =>
    a.url.localeCompare(b.url),
  );
}

export function clearTab(tabId: number): void {
  if (byTab.delete(tabId)) updateBadge(tabId);
}

/** Clear per-tab badge text without dropping the detected media list. */
export function clearPerTabBadges(): void {
  for (const tabId of byTab.keys()) setBadge("", tabId);
}

/** Re-apply per-tab media counts (after switching back to media mode). */
export function reapplyMediaBadges(): void {
  for (const tabId of byTab.keys()) updateBadge(tabId);
}

/** Media items across all tabs (badge mode "both" fallback). */
export function mediaTotal(): number {
  let n = 0;
  for (const tab of byTab.values()) n += tab.size;
  return n;
}

function updateBadge(tabId: number): void {
  // Per-tab counts belong to the "media" badge mode only; other modes
  // drive the global badge from the background (A1).
  if (currentSettings().badgeMode !== "media") {
    setBadge("", tabId);
    return;
  }
  const n = byTab.get(tabId)?.size ?? 0;
  setBadge(n > 0 ? String(n) : "", tabId);
}

// --- webRequest wiring -------------------------------------------------

interface WebRequestDetails {
  tabId?: number;
  url: string;
  originUrl?: string;
  initiator?: string;
  responseHeaders?: Array<{ name: string; value?: string }>;
}

function headerValue(
  headers: WebRequestDetails["responseHeaders"],
  name: string,
): string | undefined {
  const h = headers?.find((x) => x.name.toLowerCase() === name);
  return h?.value;
}

function onResponseStarted(details: WebRequestDetails): void {
  const tabId = details.tabId ?? -1;
  if (tabId < 0) return;
  const mime = headerValue(details.responseHeaders, "content-type");
  const lenRaw = headerValue(details.responseHeaders, "content-length");
  const size = lenRaw ? Number.parseInt(lenRaw, 10) : undefined;
  let kind: MediaItem["kind"] | null = mediaKindFromMime(mime, details.url);
  if (!kind && mime?.includes("application/octet-stream") && size !== undefined && size >= LARGE_FILE_BYTES) {
    kind = "file";
  }
  if (!kind) return;
  registerMedia({
    url: details.url,
    kind,
    mime,
    size: Number.isFinite(size) ? size : undefined,
    pageUrl: details.originUrl ?? details.initiator ?? "",
    tabId,
  });
}

export function wireMediaDetection(): void {
  try {
    // C-05: responseHeaders is only populated when requested via
    // extraInfoSpec; without it mime/size were always undefined.
    api.webRequest.onResponseStarted.addListener(
      onResponseStarted,
      { urls: ["<all_urls>"] },
      ["responseHeaders"],
    );
  } catch {
    /* webRequest unavailable in this context */
  }
  api.tabs.onRemoved.addListener((tabId: number) => clearTab(tabId));
  api.tabs.onUpdated.addListener((tabId: number, info: { status?: string }) => {
    if (info.status === "loading") clearTab(tabId);
  });
}
