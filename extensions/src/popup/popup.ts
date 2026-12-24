// Popup (360×480, docs/05 section 8): connection status, takeover
// quick toggles, counts, and entry points to the picker.

import {
  api,
  getURL,
  openOptionsPage,
  openSidePanel,
  permissionsContains,
  permissionsRemove,
  permissionsRequest,
  sidePanelSupported,
  tabsCreate,
  tabsQuery,
} from "../shared/platform";
import {
  addDownload,
  getAppSettings,
  hello,
  listDownloads,
  mediaRouteUrl,
  openApp,
  NmRequestError, mediaSupported } from "../shared/protocol";
import {
  currentSettings,
  loadSettings,
  onSettingsChanged,
  saveSettings,
  wireSettingsListener,
} from "../shared/settings";
import { buildHeaders } from "../shared/headers";
import { isMagnetLink } from "../shared/filters";
import { isSendableManualUrl } from "../shared/urlSafety";
import { ensureExtLanguage, extT } from "../shared/i18n";
import type { DownloadRowLite } from "../shared/types";

const $ = (id: string) => document.getElementById(id)!;
const connText = $("connText");
const connDot = $("connDot");
const banner = $("downBanner");
let activeTabId: number | undefined;
let lang = "en";

function T(key: string): string {
  return extT(lang, key);
}

function applyLanguage(): void {
  document.title = T("popup.doc_title");
  document.querySelectorAll<HTMLElement>("[data-i18n]").forEach((el) => {
    const key = el.getAttribute("data-i18n");
    if (key) el.textContent = T(key);
  });
  document.querySelectorAll<HTMLElement>("[data-i18n-aria]").forEach((el) => {
    const key = el.getAttribute("data-i18n-aria");
    if (key) el.setAttribute("aria-label", T(key));
  });
}

async function currentTabId(): Promise<number | undefined> {
  const tabs = await tabsQuery({ active: true, currentWindow: true });
  const t = tabs[0] as { id?: number } | undefined;
  return t?.id;
}

async function refreshMediaCount(): Promise<void> {
  activeTabId = await currentTabId();
  if (activeTabId === undefined) return;
  try {
    const items = (await api.runtime.sendMessage({
      type: "get-media",
      tabId: activeTabId,
    })) as unknown[] | undefined;
    const n = items?.length ?? 0;
    $("mediaBtnText").textContent =
      n > 0 ? T("popup.media_n").replace("{n}", String(n)) : T("popup.media");
  } catch {
    /* background asleep */
  }
}

let connected = false;

function stateDotClass(state: string): string {
  if (state === "downloading" || state === "probing" || state === "merging" || state === "verifying") return "active";
  if (state === "completed") return "ok";
  if (state === "failed") return "bad";
  return "";
}

function rowStat(r: DownloadRowLite): string {
  if (r.state === "completed") return "\u2713";
  if (r.state === "failed") return "\u2715";
  const dl = Number(r.downloaded);
  const sz = Number(r.size);
  const live = stateDotClass(r.state) === "active";
  if (live && Number.isFinite(dl) && Number.isFinite(sz) && sz > 0 && dl > 0) {
    return `${Math.min(100, Math.round((dl / sz) * 100))}%`;
  }
  return "";
}

function shortName(r: DownloadRowLite): string {
  if (r.filename) return r.filename;
  try {
    return new URL(r.url).hostname || r.url;
  } catch {
    return r.url;
  }
}

function renderCounts(items: DownloadRowLite[]): void {
  let active = 0;
  let queued = 0;
  let done = 0;
  for (const r of items) {
    if (r.state === "downloading" || r.state === "probing") active++;
    else if (r.state === "queued") queued++;
    else if (r.state === "completed") done++;
  }
  $("statActive").textContent = String(active);
  $("statQueued").textContent = String(queued);
  $("statDone").textContent = String(done);
}

function renderRecent(items: DownloadRowLite[]): void {
  const list = $("recentList");
  const recent = [...items]
    .sort((a, b) => Number(b.created_at ?? 0) - Number(a.created_at ?? 0))
    .slice(0, 6);
  list.replaceChildren();
  if (recent.length === 0) {
    const empty = document.createElement("div");
    empty.className = "recent-empty";
    empty.textContent = T("popup.recent_empty");
    list.appendChild(empty);
    return;
  }
  for (const r of recent) {
    const row = document.createElement("div");
    row.className = "recent-row";
    const dot = document.createElement("span");
    dot.className = stateDotClass(r.state) ? `recent-dot ${stateDotClass(r.state)}` : "recent-dot";
    const name = document.createElement("span");
    name.className = "rname";
    name.textContent = shortName(r);
    name.title = r.filename || shortName(r);
    const stat = document.createElement("span");
    stat.className = "rstat";
    stat.textContent = rowStat(r);
    row.append(dot, name, stat);
    list.appendChild(row);
  }
}

async function refreshStatus(silent = false): Promise<void> {
  if (!silent) {
    connText.textContent = T("popup.checking");
    connDot.className = "status-dot";
  }
  try {
    await hello(3500);
    connected = true;
    connText.textContent = T("popup.connected");
    connDot.className = "status-dot up";
    banner.classList.add("hidden");
    const [rows, appSettings] = await Promise.all([
      listDownloads({ limit: 200 }).catch(() => null),
      getAppSettings().catch(() => null),
    ]);
    if (rows) {
      renderCounts(rows.items);
      renderRecent(rows.items);
    }
    $("footLine").textContent = appSettings
      ? T("popup.saves_to").replace("{path}", appSettings.default_save_path)
      : T("popup.doc_title");
  } catch (e) {
    connected = false;
    connText.textContent =
      e instanceof NmRequestError && e.code === "app_unreachable"
        ? T("popup.app_not_running")
        : T("popup.could_not_connect");
    connDot.className = "status-dot down";
    banner.classList.remove("hidden");
    $("footLine").textContent = T("popup.tip_repair");
  }
}

async function init(): Promise<void> {
  wireSettingsListener();
  const settings = await loadSettings();
  lang = settings.language || "en";
  await ensureExtLanguage(lang);
  applyLanguage();
  const takeoverToggle = $("takeoverToggle") as HTMLInputElement;
  const cookiesToggle = $("cookiesToggle") as HTMLInputElement;
  takeoverToggle.checked = settings.takeoverEnabled;
  cookiesToggle.checked = settings.sendCookies;

  takeoverToggle.addEventListener("change", () => {
    void saveSettings({ takeoverEnabled: takeoverToggle.checked });
  });
  cookiesToggle.addEventListener("change", async () => {
    if (cookiesToggle.checked) {
      const granted = await permissionsRequest({ permissions: ["cookies"] });
      if (!granted) {
        cookiesToggle.checked = false;
        return;
      }
    } else {
      await permissionsRemove({ permissions: ["cookies"] }).catch(() => false);
    }
    void saveSettings({ sendCookies: cookiesToggle.checked });
  });

  // Per-site pill pause (A3): only meaningful on real web pages.
  try {
    const tabs = await tabsQuery({ active: true, currentWindow: true });
    const tabUrl = typeof tabs[0]?.url === "string" ? tabs[0].url : "";
    const siteHost = /^https?:\/\//i.test(tabUrl) ? new URL(tabUrl).hostname : "";
    if (siteHost) {
      const pillSiteRow = $("pillSiteRow");
      const pillSiteToggle = $("pillSiteToggle") as HTMLInputElement;
      pillSiteRow.classList.remove("hidden");
      pillSiteToggle.checked = settings.pillOffHosts.includes(siteHost);
      pillSiteToggle.addEventListener("change", async () => {
        const fresh = await loadSettings();
        const hosts = new Set(fresh.pillOffHosts);
        if (pillSiteToggle.checked) hosts.add(siteHost);
        else hosts.delete(siteHost);
        await saveSettings({ pillOffHosts: [...hosts] });
      });
    }
  } catch {
    /* no tab context — row stays hidden */
  }

  onSettingsChanged((s) => {
    takeoverToggle.checked = s.takeoverEnabled;
    cookiesToggle.checked = s.sendCookies;
    if ((s.language || "en") !== lang) {
      lang = s.language || "en";
      void ensureExtLanguage(lang).then(() => applyLanguage());
      void refreshMediaCount();
    }
  });

  // Reflect a pre-granted cookies permission honestly.
  permissionsContains({ permissions: ["cookies"] }).then((granted) => {
    if (!granted && cookiesToggle.checked) cookiesToggle.checked = false;
  });

  $("openAppBtn").addEventListener("click", () => {
    void openApp().then(() => refreshStatus()).catch(() => refreshStatus());
  });
  $("openAppBtn2").addEventListener("click", () => {
    void openApp().then(() => refreshStatus()).catch(() => refreshStatus());
  });
  $("retryBtn").addEventListener("click", () => void refreshStatus());
  $("settingsBtn").addEventListener("click", () => openOptionsPage());

  // Link field (docs/05 §5): direct URL/magnet hand-off from the popup.
  const linkInput = $("linkInput") as HTMLInputElement;
  const linkMsg = $("linkMsg");
  const linkDlBtn = $("linkDlBtn") as HTMLButtonElement;
  linkInput.placeholder = T("popup.link_ph");
  const sendLink = async (): Promise<void> => {
    const raw = linkInput.value.trim();
    if (!isSendableManualUrl(raw)) {
      linkMsg.textContent = T("popup.link_invalid");
      linkMsg.classList.remove("hidden");
      return;
    }
    linkMsg.classList.add("hidden");
    linkDlBtn.disabled = true;
    try {
      const settings = currentSettings();
      if (isMagnetLink(raw)) {
        await addDownload({ url: raw }, 8000);
      } else {
        const headers = await buildHeaders(raw, { settings });
        await addDownload({
          url: raw,
          headers: Object.keys(headers).length ? headers : undefined,
        });
      }
      linkInput.value = "";
      linkMsg.textContent = T("popup.link_added");
      linkMsg.classList.remove("hidden");
      window.setTimeout(() => linkMsg.classList.add("hidden"), 2500);
      void refreshStatus();
    } catch (e) {
      linkMsg.textContent =
        e instanceof NmRequestError && e.code === "app_unreachable"
          ? T("popup.app_not_running")
          : e instanceof Error ? e.message : String(e);
      linkMsg.classList.remove("hidden");
      if (e instanceof NmRequestError && e.code === "app_unreachable") {
        banner.classList.remove("hidden");
      }
    } finally {
      linkDlBtn.disabled = false;
    }
  };
  linkDlBtn.addEventListener("click", () => void sendLink());
  linkInput.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      void sendLink();
    }
  });

  // Try on this page (docs/05 §11.1.3): hand the page URL to the app's
  // Media view — the app runs yt-dlp and shows formats or a guided error.
  $("tryPageBtn").addEventListener("click", async () => {
    const tabs = await tabsQuery({ active: true, currentWindow: true });
    const url = typeof tabs[0]?.url === "string" ? tabs[0].url : "";
    if (!/^https?:/i.test(url)) return; // chrome:// etc. cannot be probed
    await tabsCreate({ url: mediaRouteUrl(url) }).catch(() => undefined);
    window.close();
  });

  // Side panel (A4): offer docking when the browser supports it. The
  // button stays hidden inside the panel itself — it is already open.
  if (sidePanelSupported() && !document.body.classList.contains("panel")) {
    const panelBtn = $("panelBtn");
    panelBtn.classList.remove("hidden");
    panelBtn.addEventListener("click", async () => {
      const tabs = await tabsQuery({ active: true, currentWindow: true }).catch(() => []);
      const wid = typeof tabs[0]?.windowId === "number" ? tabs[0].windowId : undefined;
      await openSidePanel(wid);
      window.close();
    });
  }
  $("pickerBtn").addEventListener("click", async () => {
    const tabId = await currentTabId();
    if (tabId !== undefined) {
      await tabsCreate({
        url: getURL(`picker/index.html?tab=${tabId}&mode=links`),
      }).catch(() => undefined);
    }
  });
  $("mediaBtn").addEventListener("click", async () => {
    const tabId = await currentTabId();
    if (tabId !== undefined) {
      // docs/05 §11.1: the app answers media_supported from its full
      // extractor list; the picker then offers format choices.
      const tabs = await tabsQuery({ active: true, currentWindow: true });
      const tabUrl = typeof tabs[0]?.url === "string" ? tabs[0].url : "";
      const supported = /^https?:/i.test(tabUrl) ? await mediaSupported(tabUrl) : false;
      const extra = supported ? "&supported=1" : "";
      await tabsCreate({
        url: getURL(`picker/index.html?tab=${tabId}&mode=media${extra}`),
      }).catch(() => undefined);
    }
  });

  void refreshStatus();
  void refreshMediaCount();

  // Live recent-sends + counts while the popup is open (A2). The
  // interval dies with the popup page, so nothing needs clearing.
  window.setInterval(() => {
    if (!connected) {
      // Self-heal: a transient failure (app restarting, slow first
      // list) used to leave the popup stuck on "not connected".
      void refreshStatus(true);
      return;
    }
    void listDownloads({ limit: 200 })
      .then((rows) => {
        renderCounts(rows.items);
        renderRecent(rows.items);
      })
      .catch(() => {
        connected = false;
      });
  }, 2000);
}

void init();
