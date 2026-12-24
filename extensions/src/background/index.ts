// Getrix extension background (Chromium MV3 service worker /
// Firefox MV3 event page). Wiring only — logic lives in takeover.ts,
// media.ts and menus.ts (docs/05 sections 3-5).
//
// C-02: EVERY listener is registered synchronously at module top
// level, before any await. MV3 dispatches the event that woke the
// worker after the synchronous evaluation pass; listeners added
// after an await can miss that very download/message. Handlers
// await settingsReady internally instead.

import { api, getURL, setBadge, setBadgeColor, tabsCreate, tabsQuery } from "../shared/platform";
import {
  currentSettings,
  loadSettings,
  onSettingsChanged,
  saveSettings,
  wireSettingsListener,
  type ExtensionSettings,
} from "../shared/settings";
import {
  handleDeterminingFilename,
  handleDownloadCreated,
  registerBypass,
} from "./takeover";
import {
  clearPerTabBadges,
  mediaForTab,
  mediaTotal,
  registerMedia,
  reapplyMediaBadges,
  wireMediaDetection,
} from "./media";
import { manualSend, openPicker, setupMenus, wireMenus } from "./menus";
import {
  getAppSettings,
  listDownloads,
  mediaProbe,
  mediaRouteUrl,
  mediaSupported,
  onPush,
  NmRequestError,
} from "../shared/protocol";
import { ensureExtLanguage, extDict, normalizeExtLang } from "../shared/i18n";
import { isHttpUrl, isPrivateHost, isSendablePageUrl, MAX_URL_LEN } from "../shared/urlSafety";
import { browserId } from "../shared/browserId";
import type { DownloadItemLite, MediaItem } from "../shared/types";

/** Memoised settings load; handlers await this, never defaults. */
const settingsReady = loadSettings().catch(() => currentSettings());

// --- runtime messages: sender + schema binding (audit low) --------
// Content-script messages must come from a real tab/frame on an
// http(s) page, and the page URL is taken from the sender, never
// trusted from the payload. Extension-page messages (popup/picker)
// must come from our own extension origin. Every field is
// type/length checked before use; unknown types are dropped.

interface Sender {
  id?: string;
  url?: string;
  frameId?: number;
  tab?: { id?: number; url?: string };
}

function extensionBase(): string {
  try {
    return getURL("");
  } catch {
    return "";
  }
}

function isExtensionPage(sender: Sender): boolean {
  const base = extensionBase();
  return !!base && typeof sender.url === "string" && sender.url.startsWith(base);
}

function isContentSender(sender: Sender): boolean {
  if (isExtensionPage(sender)) return false;
  if (!sender.tab || !Number.isInteger(sender.tab.id)) return false;
  const frameUrl = sender.url ?? sender.tab.url ?? "";
  return isHttpUrl(frameUrl);
}

function ownSender(sender: Sender): boolean {
  // When the browser reports our id, it must match. (No
  // externally_connectable is declared, so web pages cannot reach
  // this listener at all; this is defence in depth.)
  const id = (api as { runtime?: { id?: string } }).runtime?.id;
  return !id || !sender.id || sender.id === id;
}

function str(v: unknown, max = MAX_URL_LEN): string | undefined {
  return typeof v === "string" && v.length <= max ? v : undefined;
}

const PRESET_RE = /^(best|audio|more|\d{3,4}p)$/;

// Probe rate limits (finding 16): automatic live probes are opt-in
// (autoProbeEnabled), top-frame only, deduped/cached, and capped
// globally; gesture probes/presets get a looser cap + in-flight
// dedupe so synthetic/repeated clicks cannot spam the app.
const liveProbeTimes: number[] = [];
const liveProbeCache = new Map<string, { at: number; supported: boolean }>();
const gestureTimes: number[] = [];
const gestureInFlight = new Set<string>();

function rateOk(times: number[], max: number, windowMs: number, minGapMs = 0): boolean {
  const now = Date.now();
  while (times.length && now - times[0]! > windowMs) times.shift();
  if (times.length >= max) return false;
  if (minGapMs && times.length && now - times[times.length - 1]! < minGapMs) return false;
  times.push(now);
  return true;
}

function onRuntimeMessage(
  rawMsg: unknown,
  sender: Sender,
  sendResponse: (r: unknown) => void,
): boolean {
  if (!rawMsg || typeof rawMsg !== "object" || Array.isArray(rawMsg)) return false;
  if (!ownSender(sender)) return false;
  const msg = rawMsg as Record<string, unknown>;
  const type = str(msg.type, 32);
  if (!type) return false;
  const content = isContentSender(sender);
  const extPage = isExtensionPage(sender);
  const tabUrl = sender.tab?.url;
  const frameUrl = sender.url ?? tabUrl;
  const topFrame = sender.frameId === undefined || sender.frameId === 0;

  switch (type) {
    case "get-locale": {
      if (!content && !extPage) return false;
      const lang = normalizeExtLang(str(msg.lang, 16));
      void ensureExtLanguage(lang).then(() =>
        sendResponse({ dict: extDict(lang) ?? null }),
      );
      return true;
    }
    case "alt-bypass": {
      if (!content) return false;
      const url = str(msg.url);
      if (url && isSendablePageUrl(url, frameUrl)) {
        registerBypass(sender.tab?.id, url);
      }
      return false;
    }
    case "media-found": {
      if (!content || !Array.isArray(msg.items)) return false;
      const items = msg.items.slice(0, 50);
      void settingsReady.then(() => {
        for (const raw of items) {
          if (!raw || typeof raw !== "object") continue;
          const item = raw as Record<string, unknown>;
          const url = str(item.url);
          const kind = str(item.kind, 16);
          if (!url || !kind) continue;
          registerMedia({
            url,
            kind: kind as MediaItem["kind"],
            mime: str(item.mime, 128),
            size: typeof item.size === "number" ? item.size : undefined,
            title: str(item.title, 200),
            tabId: sender.tab?.id ?? -1,
            pageUrl: frameUrl ?? "",
          });
        }
      });
      return false;
    }
    case "pill-preset":
    case "pill-probe": {
      // Gesture-initiated (pill click; content side checks
      // isTrusted). Page URL is the sender tab's, top frame only.
      if (!content || !topFrame || !tabUrl || !isHttpUrl(tabUrl)) return false;
      const preset = type === "pill-preset" ? str(msg.preset, 16) : undefined;
      if (type === "pill-preset" && (!preset || !PRESET_RE.test(preset))) return false;
      const flightKey = `${type}:${preset ?? ""}:${tabUrl}`;
      if (gestureInFlight.has(flightKey) || !rateOk(gestureTimes, 30, 60_000)) {
        sendResponse({ ok: false, code: "rate_limited" });
        return false;
      }
      gestureInFlight.add(flightKey);
      const done = () => gestureInFlight.delete(flightKey);
      if (preset === "more") {
        void tabsCreate({ url: mediaRouteUrl(tabUrl) })
          .then(() => sendResponse({ ok: true }))
          .catch(() => sendResponse({ ok: false, code: "app_error" }))
          .finally(done);
        return true;
      }
      void settingsReady
        .then((s) =>
          mediaProbe({
            url: tabUrl,
            ...(type === "pill-preset" ? { preset } : { open_picker: false }),
            ...(s.sendCookies && browserId()
              ? { browser_cookies: browserId() as string }
              : {}),
          }),
        )
        .then((resp) => {
          if (type === "pill-probe") {
            sendResponse({
              ok: true,
              probe: (resp as { probe?: unknown } | undefined)?.probe ?? null,
            });
          } else if (resp?.start_error) {
            // C-11: start failure arrives inside an OK reply.
            sendResponse({ ok: false, code: "start_error", message: resp.start_error });
          } else {
            sendResponse({ ok: true });
          }
        })
        .catch((e: unknown) =>
          sendResponse({
            ok: false,
            code: e instanceof NmRequestError ? e.code : "app_error",
            message: e instanceof Error ? e.message : undefined,
          }),
        )
        .finally(done);
      return true;
    }
    case "open-media-route": {
      if (!content || !topFrame || !tabUrl || !isHttpUrl(tabUrl)) return false;
      void tabsCreate({ url: mediaRouteUrl(tabUrl) })
        .then(() => sendResponse({ ok: true }))
        .catch(() => sendResponse({ ok: false, code: "app_error" }));
      return true;
    }
    case "page-supported": {
      // Automatic probe path (finding 16): opt-in setting, pill on,
      // top frame, public page, sender-bound URL, cached + capped.
      // Anything else answers from cache/allowlist-free "no" without
      // contacting the app.
      if (!content || !topFrame || !tabUrl || !isHttpUrl(tabUrl)) return false;
      if (msg.live !== true) {
        sendResponse({ supported: false });
        return false;
      }
      void (async () => {
        const settings = await settingsReady;
        let host = "";
        try {
          host = new URL(tabUrl).hostname;
        } catch {
          /* handled by isHttpUrl above */
        }
        if (
          !settings.autoProbeEnabled ||
          !settings.pillEnabled ||
          !host ||
          isPrivateHost(host)
        ) {
          return false;
        }
        const cached = liveProbeCache.get(tabUrl);
        if (cached && Date.now() - cached.at < 10 * 60_000) return cached.supported;
        if (!rateOk(liveProbeTimes, 6, 60_000, 1500)) return false;
        const supported = await mediaSupported(tabUrl, {
          live: true,
          timeoutMs: 15000,
        }).catch(() => false);
        if (liveProbeCache.size >= 200) {
          const oldest = liveProbeCache.keys().next().value;
          if (oldest !== undefined) liveProbeCache.delete(oldest);
        }
        liveProbeCache.set(tabUrl, { at: Date.now(), supported });
        return supported;
      })().then((supported) => sendResponse({ supported }));
      return true;
    }
    case "pill-download": {
      if (!content) return false;
      const url = str(msg.url);
      if (!url || !isSendablePageUrl(url, frameUrl)) {
        sendResponse({ ok: false });
        return false;
      }
      void manualSend(url, { referer: frameUrl, pageDerived: true }).then((ok) => {
        sendResponse({ ok });
      });
      return true;
    }
    case "pill-playlist": {
      if (!content || !topFrame) return false;
      const tid = sender.tab?.id;
      if (tid !== undefined) openPicker(tid, "links", { videos: true });
      return false;
    }
    case "get-media": {
      // Extension pages only (popup/picker); a content script must
      // not read another tab's detected media.
      if (!extPage) return false;
      const tabId =
        typeof msg.tabId === "number" && Number.isInteger(msg.tabId)
          ? msg.tabId
          : -1;
      sendResponse(tabId >= 0 ? mediaForTab(tabId) : []);
      return false;
    }
    default:
      return false;
  }
}

// --- badge modes (A1) --------------------------------------------------
// "media": per-tab counts (media.ts). "active"/"both": a global badge
// refreshed from the app's queue on an alarm (MV3 workers sleep, so a
// timer alone would go stale). "both" falls back to the media total.

const BADGE_ALARM = "getrix-badge-refresh";
const ACTIVE_STATES = new Set(["downloading", "probing", "merging", "verifying"]);

function clearAlarm(): void {
  try {
    const r = api.alarms?.clear?.(BADGE_ALARM);
    if (r && typeof r.catch === "function") r.catch(() => undefined);
  } catch {
    /* alarms unavailable */
  }
}

async function refreshActiveBadge(): Promise<void> {
  const mode = currentSettings().badgeMode;
  if (mode !== "active" && mode !== "both") {
    setBadge("");
    return;
  }
  try {
    const rows = await listDownloads({ limit: 500 });
    let active = 0;
    for (const r of rows.items) if (r.state && ACTIVE_STATES.has(r.state)) active++;
    let text = active > 0 ? String(active) : "";
    if (!text && mode === "both") {
      const m = mediaTotal();
      text = m > 0 ? String(m) : "";
    }
    setBadge(text.slice(0, 4));
  } catch {
    /* app unreachable — keep the last badge */
  }
}

async function applyBadgeMode(s: ExtensionSettings): Promise<void> {
  clearPerTabBadges();
  setBadge("");
  if (s.badgeMode === "media") {
    clearAlarm();
    reapplyMediaBadges();
    return;
  }
  if (s.badgeMode === "off") {
    clearAlarm();
    return;
  }
  try {
    api.alarms?.create?.(BADGE_ALARM, { periodInMinutes: 0.5 });
  } catch {
    /* no alarms permission — badge stays until the next wake */
  }
  void refreshActiveBadge();
}

/** Mirrors the app's UI language into extension settings (read-only). */
async function syncLanguageFromApp(current: string): Promise<void> {
  try {
    const app = await getAppSettings();
    const lang = normalizeExtLang(app?.ui_language);
    if (lang !== current) {
      await saveSettings({ language: lang });
      await ensureExtLanguage(lang);
      void setupMenus();
    }
  } catch {
    /* app offline — keep last known language */
  }
}

// --- synchronous listener registration (C-02) -------------------------

wireSettingsListener();
wireMediaDetection();
wireMenus();
setBadgeColor("#e87c2e");

api.alarms?.onAlarm?.addListener((alarm: { name?: string }) => {
  if (alarm?.name === BADGE_ALARM) {
    void settingsReady.then(() => refreshActiveBadge());
  }
});

// Keyboard shortcuts (A5): commands are rebindable in the browser's
// extension-shortcuts page; descriptions are store-facing English.
api.commands?.onCommand?.addListener((command: string) => {
  void (async () => {
    const tabs = await tabsQuery({ active: true, currentWindow: true });
    const tab = tabs[0] as { id?: number; url?: string } | undefined;
    if (!tab) return;
    if (command === "try-page" && tab.url && /^https?:/i.test(tab.url)) {
      await tabsCreate({ url: mediaRouteUrl(tab.url) }).catch(() => undefined);
    } else if (command === "page-links" && tab.id !== undefined) {
      openPicker(tab.id, "links");
    }
  })();
});

let lastLang = currentSettings().language ?? "en";
onSettingsChanged((s) => {
  void applyBadgeMode(s);
  const lang = s.language ?? "en";
  if (lang !== lastLang) {
    lastLang = lang;
    void ensureExtLanguage(lang).then(() => setupMenus());
  }
});

// G6: live pushes from the app (settings_changed / download_state).
onPush("settings_changed", () => {
  void syncLanguageFromApp(currentSettings().language ?? "en");
});
onPush("download_state", () => {
  void refreshActiveBadge();
});

api.downloads.onCreated.addListener((item: DownloadItemLite) => {
  void handleDownloadCreated(item);
});
// Filename hold (takeover.ts header): defers the browser's native
// Save dialog — shown by default in Brave ("Ask where to save") —
// until the takeover verdict, so a handed-off download never opens
// it. Optional-chained: absent on browsers without the event.
api.downloads.onDeterminingFilename?.addListener(
  (item: DownloadItemLite, suggest: (s?: { filename?: string }) => void) =>
    handleDeterminingFilename(item, suggest),
);
api.runtime.onMessage.addListener(onRuntimeMessage);
api.runtime.onStartup?.addListener?.(() => {
  void setupMenus().catch(() => undefined);
});
api.runtime.onInstalled.addListener(
  async (details: { reason?: string }) => {
    await setupMenus().catch(() => undefined);
    if (details.reason === "install") {
      await tabsCreate({ url: getURL("first-run/index.html") }).catch(
        () => undefined,
      );
    }
  },
);

// Async startup work AFTER listeners exist: badge mode, language
// dictionary, and mirroring the app UI language (read-only).
void settingsReady.then(async (saved) => {
  lastLang = saved.language ?? "en";
  await ensureExtLanguage(saved.language);
  await applyBadgeMode(saved);
  void syncLanguageFromApp(saved.language ?? "en");
});
