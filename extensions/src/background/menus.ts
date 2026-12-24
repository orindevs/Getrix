// Context menus (docs/05 section 3): download link/image/audio/video,
// download-all picker, grab media, selected links, copy link, open app.

import {
  api,
  copyText,
  executeInTab,
  getURL,
  isFirefox,
  menusCreate,
  menusRemoveAll,
  notify,
  menusUpdate,
  openSidePanel,
  sidePanelSupported,
  tabsCreate,
} from "../shared/platform";
import { addBatch, addDownload, mediaRouteUrl, openApp } from "../shared/protocol";
import { loadSettings } from "../shared/settings";
import { ensureExtLanguage, extT } from "../shared/i18n";
import { isChannelPage, isPlaylistPage } from "../shared/playlist";
import { buildHeaders, trimReferrer } from "../shared/headers";
import { isSendableManualUrl, isSendablePageUrl } from "../shared/urlSafety";
import { isMagnetLink } from "../shared/filters";

const MENU_IDS = {
  link: "getrix-link",
  magnet: "getrix-magnet",
  image: "getrix-image",
  audio: "getrix-audio",
  video: "getrix-video",
  pageAll: "getrix-page-all",
  pageMedia: "getrix-page-media",
  tryPage: "getrix-try-page",
  videos: "getrix-videos",
  selection: "getrix-selection",
  copy: "getrix-copy",
  open: "getrix-open",
  panel: "getrix-panel",
} as const;

export async function setupMenus(): Promise<void> {
  await menusRemoveAll();
  let lang: string | undefined;
  try {
    lang = (await loadSettings()).language;
  } catch {
    lang = undefined;
  }
  await ensureExtLanguage(lang);
  const T = (key: string, fallback: string) => extT(lang, key) || fallback;
  // MV3 toolbar context is "action" (Firefox MV3 too); creation falls
  // back to browser_action / sidebar_action below where needed.
  const actionContext = "action";
  const items: Array<Record<string, unknown>> = [
    { id: MENU_IDS.link, title: T("menu.link", "Download link with Getrix"), contexts: ["link"] },
    { id: MENU_IDS.magnet, title: T("menu.magnet", "Send magnet link to Getrix"), contexts: ["link"], targetUrlPatterns: ["magnet:*"] },
    { id: MENU_IDS.image, title: T("menu.image", "Download image with Getrix"), contexts: ["image"] },
    { id: MENU_IDS.audio, title: T("menu.audio", "Download audio with Getrix"), contexts: ["audio"] },
    { id: MENU_IDS.video, title: T("menu.video", "Download video with Getrix"), contexts: ["video"] },
    { id: MENU_IDS.selection, title: T("menu.selection", "Download selected links with Getrix"), contexts: ["selection"] },
    { id: MENU_IDS.copy, title: T("menu.copy", "Copy link for Getrix"), contexts: ["link"] },
    { id: MENU_IDS.pageAll, title: T("menu.pageAll", "Download all links from this page…"), contexts: ["page"] },
    { id: MENU_IDS.pageMedia, title: T("menu.pageMedia", "Grab media from this page…"), contexts: ["page"] },
    { id: MENU_IDS.tryPage, title: T("menu.try_page", "Try on this page with Getrix"), contexts: ["page"] },
    { id: MENU_IDS.videos, title: T("menu.videos", "Download videos from this page…"), contexts: ["page"], visible: true },
    { id: MENU_IDS.open, title: T("menu.open", "Open Getrix"), contexts: [actionContext] },
    ...(sidePanelSupported()
      ? [{
          id: MENU_IDS.panel,
          title: T("menu.open_panel", "Open side panel"),
          contexts: [actionContext],
        }]
      : []),
  ];
  for (const item of items) {
    const created = await menusCreate(item);
    if (!created && (item.contexts as string[]).includes(actionContext)) {
      // Older Firefox / Opera sidebar: retry under legacy contexts.
      for (const ctx of ["browser_action", "sidebar_action"]) {
        if (await menusCreate({ ...item, contexts: [ctx] })) break;
      }
    }
  }
}

export function openPicker(
  tabId: number,
  mode: "links" | "media",
  opts: { videos?: boolean } = {},
): void {
  const extra = opts.videos ? "&videos=1" : "";
  void tabsCreate({
    url: getURL(`picker/index.html?tab=${tabId}&mode=${mode}${extra}`),
  }).catch(() => undefined);
}

/** Sends one URL to Getrix with the configured header forwarding. */
export async function manualSend(
  url: string,
  opts: { referer?: string; filename?: string; pageDerived?: boolean } = {},
): Promise<boolean> {
  try {
    // Scheme allowlist on every send path (finding 19): manual
    // context-menu/popup sends are http/https/magnet; page-derived
    // sends (pill) additionally reject private targets unless the
    // initiating page is on that same site.
    if (opts.pageDerived) {
      if (!isSendablePageUrl(url, opts.referer)) return false;
    } else if (!isSendableManualUrl(url)) {
      return false;
    }
    const settings = await loadSettings();
    if (isMagnetLink(url)) {
      await addDownload({ url }, 8000);
      return true;
    }
    const headers = await buildHeaders(url, {
      referer: opts.referer,
      initiator: opts.referer,
      settings,
    });
    await addDownload(
      {
        url,
        filename: opts.filename?.slice(0, 255),
        referer: trimReferrer(opts.referer, url),
        headers: Object.keys(headers).length ? headers : undefined,
      },
      8000,
    );
    return true;
  } catch {
    return false;
  }
}

/** Self-contained page function: links inside the current selection. */
function collectSelectedLinks(): string[] {
  const sel = window.getSelection();
  if (!sel || sel.rangeCount === 0) return [];
  const urls = new Set<string>();
  const grab = (node: Node | null) => {
    if (!node) return;
    if (node.nodeType === 1) {
      const el = node as Element;
      if (el.tagName === "A") {
        const href = (el as HTMLAnchorElement).href;
        if (href && /^https?:\/\//i.test(href)) urls.add(href);
      }
      el.querySelectorAll?.("a[href]").forEach((a) => {
        const href = (a as HTMLAnchorElement).href;
        if (/^https?:\/\//i.test(href)) urls.add(href);
      });
    }
  };
  for (let i = 0; i < sel.rangeCount; i++) {
    const range = sel.getRangeAt(i);
    grab(range.startContainer.nodeType === 1 ? range.startContainer : range.startContainer.parentElement);
    grab(range.endContainer.nodeType === 1 ? range.endContainer : range.endContainer.parentElement);
    try {
      const frag = range.cloneContents();
      frag.querySelectorAll("a[href]").forEach((a) => {
        const href = (a as HTMLAnchorElement).href;
        if (/^https?:\/\//i.test(href)) urls.add(href);
      });
    } catch {
      /* detached range — container walk above still applies */
    }
  }
  return [...urls].slice(0, 100);
}

interface MenuClickInfo {
  menuItemId: string;
  linkUrl?: string;
  srcUrl?: string;
}

export async function onMenuClicked(
  info: MenuClickInfo,
  tab?: { id?: number; url?: string },
): Promise<void> {
  const tabId = tab?.id;
  switch (info.menuItemId) {
    case MENU_IDS.magnet:
      if (!info.linkUrl || !isMagnetLink(info.linkUrl)) { notify("Not a magnet link", "Choose a magnet link to send."); return; }
      notify(await manualSend(info.linkUrl) ? "Sent to Getrix" : "Getrix is not reachable", "Check Getrix for the torrent.");
      return;
    case MENU_IDS.link:
    case MENU_IDS.image:
    case MENU_IDS.audio:
    case MENU_IDS.video: {
      const url = info.linkUrl ?? info.srcUrl;
      if (!url) return;
      if (!isSendableManualUrl(url)) {
        // blob:/data: media cannot be fetched by the app (C-13).
        notify("Cannot send this media", "Only web (http/https) and magnet links can be sent to Getrix.");
        return;
      }
      const ok = await manualSend(url, { referer: tab?.url });
      notify(
        ok ? "Sent to Getrix" : "Getrix is not reachable",
        ok ? "Download started in Getrix." : "Open Getrix and try again.",
      );
      return;
    }
    case MENU_IDS.copy: {
      if (!info.linkUrl || !isSendableManualUrl(info.linkUrl)) return;
      const ok = await copyText(info.linkUrl, tabId);
      notify(
        ok ? "Copied" : "Copy failed",
        ok
          ? "Link copied — Getrix watches the clipboard."
          : "The browser blocked clipboard access.",
      );
      return;
    }
    case MENU_IDS.pageAll:
      if (tabId !== undefined) openPicker(tabId, "links");
      return;
    case MENU_IDS.pageMedia:
      if (tabId !== undefined) openPicker(tabId, "media");
      return;
    case MENU_IDS.tryPage: {
      // docs/05 §11.1.3: the app runs yt-dlp on the page URL and shows
      // the format picker (or a guided error) — no allowlist needed.
      const pageUrl = tab?.url;
      if (pageUrl && /^https?:/i.test(pageUrl)) {
        await tabsCreate({ url: mediaRouteUrl(pageUrl) }).catch(() => undefined);
      }
      return;
    }
    case MENU_IDS.videos:
      if (tabId !== undefined) openPicker(tabId, "links", { videos: true });
      return;
    case MENU_IDS.selection: {
      if (tabId === undefined) return;
      let urls: string[] | null;
      try {
        urls = await executeInTab<string[]>(tabId, collectSelectedLinks);
      } catch {
        notify("Cannot read this page", "Getrix cannot access this page to collect the selected links.");
        return;
      }
      // Page-derived batch: drop file/ftp/LAN-cross-site links
      // (finding 19) and cap the batch.
      urls = (urls ?? [])
        .filter((u) => typeof u === "string" && isSendablePageUrl(u, tab?.url))
        .slice(0, 100);
      if (!urls.length) {
        notify("No links selected", "Select links or a region containing links first.");
        return;
      }
      try {
        const settings = await loadSettings();
        // UA + referer like every other send path; cookies are
        // per-URL and never shared across a batch (C-21).
        const headers = await buildHeaders(tab?.url ?? urls[0]!, {
          referer: tab?.url,
          initiator: tab?.url,
          settings: { ...settings, sendCookies: false },
        });
        const res = await addBatch(
          urls,
          {
            referer: trimReferrer(tab?.url, urls[0]!),
            headers: Object.keys(headers).length ? headers : undefined,
          },
          20000,
        );
        notify(
          "Sent to Getrix",
          `${res.added.length} link(s) queued${res.failed.length ? `, ${res.failed.length} failed` : ""}.`,
        );
      } catch {
        notify("Getrix is not reachable", "Open Getrix and try again.");
      }
      return;
    }
    case MENU_IDS.open:
      try {
        await openApp();
      } catch {
        notify("Getrix could not be started", "Check that Getrix is installed.");
      }
      return;
    case MENU_IDS.panel:
      await openSidePanel();
      return;
  }
}

export function wireMenus(): void {
  try {
    api.contextMenus.onClicked.addListener(
      (info: MenuClickInfo, tab?: { id?: number; url?: string }) => {
        void onMenuClicked(info, tab);
      },
    );
  } catch {
    /* contextMenus unavailable */
  }
  // A6: show "Download videos…" only on playlist/channel pages.
  try {
    api.contextMenus.onShown?.addListener(
      (info: { menuId?: string | string[] }, tab?: { url?: string }) => {
        const ids = Array.isArray(info?.menuId) ? info.menuId : [info?.menuId];
        if (!ids.includes(MENU_IDS.videos)) return;
        const url = tab?.url ?? "";
        void menusUpdate(MENU_IDS.videos, {
          visible: isPlaylistPage(url) || isChannelPage(url),
        });
      },
    );
  } catch {
    /* onShown unsupported — the item keeps its created visibility */
  }
}
