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
import { ensureExtLanguage, normalizeExtLang } from "../shared/i18n";
import { buildHeaders } from "../shared/headers";
import type { DownloadItemLite, MediaItem } from "../shared/types";

/** Memoised settings load; handlers await this, never defaults. */
const settingsReady = loadSettings().catch(() => currentSettings());

interface RuntimeMessage {
  type: string;
  url?: string;
  pageUrl?: string;
  preset?: string;
  tabId?: number;
  items?: MediaItem[];
  live?: boolean;
}

function onRuntimeMessage(
  msg: RuntimeMessage,
  sender: { tab?: { id?: number; url?: string }; frameId?: number },
  sendResponse: (r: unknown) => void,
): boolean {
  switch (msg.type) {
    case "alt-bypass":
      registerBypass(sender.tab?.id, msg.url ?? "");
      return false;
    case "media-found":
      void settingsReady.then(() => {
        for (const item of msg.items ?? []) {
          registerMedia({
            ...item,
            tabId: sender.tab?.id ?? item.tabId ?? -1,
            pageUrl: item.pageUrl || sender.tab?.url || "",
          });
        }
      });
      return false;
    case "pill-preset":
      if (msg.pageUrl) {
        // "More formats" is not a download: deep-link the app's Media
        // view so it probes the page and shows the format picker
        // (docs/05 §11.1.3). Concrete presets still probe + start here.
        if (msg.preset === "more") {
          void tabsCreate({ url: mediaRouteUrl(msg.pageUrl) })
            .then(() => sendResponse({ ok: true }))
            .catch(() => sendResponse({ ok: false, code: "app_error" }));
          return true;
        }
        void (async () => {
          const settings = await settingsReady;
          const headers = await buildHeaders(msg.pageUrl!, {
            referer: msg.pageUrl,
            settings,
          }).catch(() => ({}) as Record<string, string>);
          return mediaProbe({
            url: msg.pageUrl!,
            preset: msg.preset,
            ...(headers.Cookie ? { cookie_header: headers.Cookie } : {}),
            ...(Object.keys(headers).length ? { headers } : {}),
          });
        })()
          .then((resp) =>
            // C-11: start failure arrives inside an OK reply.
            resp?.start_error
              ? sendResponse({ ok: false, code: "start_error", message: resp.start_error })
              : sendResponse({ ok: true }),
          )
          .catch((e: unknown) =>
            sendResponse({
              ok: false,
              code: e instanceof NmRequestError ? e.code : "app_error",
            }),
          );
        return true; // async response
      }
      return false;
    case "open-media-route":
      // Pill dead-end escape (A8): "Set up video tools" opens the app's
      // Media view / Settings → Downloads (media tools live there).
      void tabsCreate({ url: mediaRouteUrl(msg.url) })
        .then(() => sendResponse({ ok: true }))
        .catch(() => sendResponse({ ok: false, code: "app_error" }));
      return true;
    case "pill-probe":
      // Format-menu probe for the pill / corner tab (docs/05 §11.5):
      // metadata only — no download starts without a preset.
      if (msg.pageUrl) {
        void (async () => {
          const settings = await settingsReady;
          const headers = await buildHeaders(msg.pageUrl!, {
            referer: msg.pageUrl,
            settings,
          }).catch(() => ({}) as Record<string, string>);
          return mediaProbe({
            url: msg.pageUrl!,
            open_picker: false,
            ...(headers.Cookie ? { cookie_header: headers.Cookie } : {}),
            ...(Object.keys(headers).length ? { headers } : {}),
          });
        })()
          .then((resp) =>
            sendResponse({
              ok: true,
              probe: (resp as { probe?: unknown } | undefined)?.probe ?? null,
            }),
          )
          .catch((e: unknown) =>
            sendResponse({
              ok: false,
              code: e instanceof NmRequestError ? e.code : "app_error",
            }),
          );
        return true; // async response
      }
      return false;
    case "page-supported":
      // Content script can't open native-messaging ports itself.
      // Live probes get a longer timeout (yt-dlp ≤10 s, docs/06 §4).
      if (msg.url) {
        void (async () => {
          const settings = await settingsReady;
          // C-14: a live probe makes the app fetch the visited URL;
          // only from the top frame and only when the pill is on.
          const live =
            msg.live === true &&
            settings.pillEnabled &&
            (sender.frameId === undefined || sender.frameId === 0);
          if (msg.live === true && !live) return false;
          return mediaSupported(msg.url!, {
            live,
            timeoutMs: live ? 15000 : 4000,
          });
        })().then((supported) => sendResponse({ supported }));
        return true; // async response
      }
      return false;
    case "pill-download":
      if (msg.url) {
        void manualSend(msg.url, { referer: msg.pageUrl }).then((ok) => {
          sendResponse({ ok });
        });
        return true; // async response
      }
      return false;
    case "pill-playlist": {
      // A6: playlist pill/tab item — open the picker scoped to video links.
      const tid = sender.tab?.id;
      if (tid !== undefined) openPicker(tid, "links", { videos: true });
      return false;
    }
    case "get-media":
      sendResponse(mediaForTab(msg.tabId ?? sender.tab?.id ?? -1));
      return false;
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
