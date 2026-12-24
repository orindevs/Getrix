// Content script (docs/05 section 5): the in-page pill over <video>
// elements, the Alt-click takeover bypass, and media reporting.
// The pill lives in a CLOSED shadow root so page CSS/JS cannot reach
// or restyle it. Motion: 200ms --ease-out opacity/transform only
// (Emil review: no layout properties, no scale(0), reduced-motion
// respected).

import { api } from "../shared/platform";
import {
  currentSettings,
  loadSettings,
  onSettingsChanged,
  wireSettingsListener,
  type ExtensionSettings,
} from "../shared/settings";
import { ensureExtLanguage, extT } from "../shared/i18n";
import { hostOf } from "../shared/filters";
import { isPrivateHost, isSendablePageUrl } from "../shared/urlSafety";
import { isAllowlisted } from "../shared/siteAllowlist";
import { buildMenuRows, probeErrorView, type ProbeInfo } from "../shared/probeMenu";
import { countPlaylistVideos, isPlaylistPage } from "../shared/playlist";
import { isYouTubeNonVideoPage, isYouTubeVideoPage } from "../shared/youtube";

// Injected by build.mjs (docs/05 section 11.4 channels).
declare const __CHANNEL__: "store" | "direct";
const CHANNEL: string =
  typeof __CHANNEL__ !== "undefined" ? __CHANNEL__ : "direct";

let settings: ExtensionSettings = currentSettings();

function T(key: string): string {
  return extT(settings.language || "en", key);
}
let siteDisabled = false;

function refreshSiteDisabled(): void {
  siteDisabled = settings.siteOverrides[hostOf(location.href)] === "bypass";
}

function pillAllowed(): boolean {
  if (!settings.pillEnabled || siteDisabled) return false;
  // Per-site pill pause from the popup (A3) — takeover keeps working.
  return !settings.pillOffHosts?.includes(hostOf(location.href));
}

// --- pill DOM (closed shadow) ------------------------------------------

// No identifying attribute and no DOM node at all until the pill
// or tab first shows: a page should not be able to fingerprint the
// extension on pages where Getrix never appears (audit low). The
// closed shadow root still hides the UI itself once shown.
const host = document.createElement("div");
host.style.cssText =
  "position:fixed;z-index:2147483647;left:0;top:0;width:0;height:0;pointer-events:none;";
function ensureHost(): void {
  if (!host.isConnected) document.documentElement.appendChild(host);
}
const shadow = host.attachShadow({ mode: "closed" });
// Rim tokens, defined on the host so they inherit into the shadow
// tree (page-provided variables must never reach the pill).
// Ember glass on floating chrome, solid readable menu (Qasim UI rule).
function applyTheme(): void {
  const light = matchMedia("(prefers-color-scheme: light)").matches;
  const tokens: Array<[string, string]> = light
    ? [
        ["--gx-panel", "rgba(255,252,247,.94)"],
        ["--gx-panel-solid", "#fffcf7"],
        ["--gx-panel-hover", "rgba(232,124,46,.12)"],
        ["--gx-line", "rgba(120,90,60,.28)"],
        ["--gx-ink", "#2b2118"],
        ["--gx-accent", "#b57a45"],
        ["--gx-accent-2", "#c98a4b"],
        ["--gx-ok", "#4c7a3f"],
        ["--gx-err", "#c0452f"],
        ["--gx-muted", "#7a6a58"],
        ["--gx-sky", "#3d6ea5"],
        ["--gx-shadow", "0 12px 32px rgba(60,35,10,.28)"],
      ]
    : [
        ["--gx-panel", "rgba(29,26,23,.92)"],
        ["--gx-panel-solid", "#1d1a17"],
        ["--gx-panel-hover", "rgba(232,124,46,.16)"],
        ["--gx-line", "rgba(245,239,230,.16)"],
        ["--gx-ink", "#f5efe6"],
        ["--gx-accent", "#c98a4b"],
        ["--gx-accent-2", "#c98a4b"],
        ["--gx-ok", "#7fb069"],
        ["--gx-err", "#e06c5a"],
        ["--gx-muted", "#a89f92"],
        ["--gx-sky", "#6ea8e0"],
        ["--gx-shadow", "0 12px 32px rgba(0,0,0,.45)"],
      ];
  for (const [name, value] of tokens) host.style.setProperty(name, value);
}
applyTheme();
matchMedia("(prefers-color-scheme: light)").addEventListener?.("change", applyTheme);
shadow.innerHTML = `
<style>
  /* Getrix in-page button + format menu: Rim ember glass pill,
     compact, no layout shift (fixed overlay, transform/opacity only). */
  .pill {
    position: absolute; display: inline-flex; align-items: stretch;
    pointer-events: auto; border-radius: 999px; overflow: visible;
    background: var(--gx-panel); backdrop-filter: blur(10px);
    -webkit-backdrop-filter: blur(10px);
    border: 1px solid var(--gx-line); box-shadow: var(--gx-shadow);
    color: var(--gx-ink);
    font: 600 12.5px/1.2 system-ui, -apple-system, "Segoe UI", sans-serif;
    letter-spacing: .01em; visibility: hidden; opacity: 1;
    transform: translateY(0) scale(1);
    transition: opacity 200ms cubic-bezier(.23,1,.32,1), transform 200ms cubic-bezier(.23,1,.32,1), visibility 0s 200ms;
    user-select: none; white-space: nowrap;
  }
  .pill.show { visibility: visible;
    transition: opacity 200ms cubic-bezier(.23,1,.32,1), transform 200ms cubic-bezier(.23,1,.32,1), visibility 0s; }
  @starting-style { .pill.show { opacity: 0; transform: translateY(8px) scale(.98); } }
  .pill.no-motion { transition: none; }
  .pill button, .tab {
    appearance: none; border: 0; background: transparent; color: inherit;
    font: inherit; cursor: pointer;
    display: inline-flex; align-items: center; gap: 8px;
  }
  .pill button { padding: 8px 14px; border-radius: 999px; }
  .pill button:active, .tab:active { transform: scale(.97); }
  .pill button:focus-visible, .tab:focus-visible, .menu button:focus-visible {
    outline: 2px solid var(--gx-accent); outline-offset: -2px; }
  .pill button:disabled, .tab:disabled { color: var(--gx-muted); cursor: wait; }
  .pill .more { border-left: 1px solid var(--gx-line); padding: 8px 10px; border-radius: 0 999px 999px 0; }
  .pill svg, .tab svg { flex: none; }
  .chip {
    display: inline-flex; align-items: center; justify-content: center;
    width: 22px; height: 22px; border-radius: 50%; color: #fff; flex: none;
    background: var(--gx-accent);
  }
  .menu {
    position: absolute; top: calc(100% + 8px); right: 0; width: 284px;
    background: var(--gx-panel-solid); border: 1px solid var(--gx-line);
    border-radius: 16px; box-shadow: var(--gx-shadow); padding: 6px;
    display: none; max-height: min(380px, 70vh); overflow: auto;
    color: var(--gx-ink);
    font: 500 12.5px/1.35 system-ui, -apple-system, "Segoe UI", sans-serif;
  }
  .menu.open { display: block; animation: gx-in 160ms cubic-bezier(.23,1,.32,1); }
  @keyframes gx-in { from { opacity: 0; transform: translateY(-4px) scale(.99); } }
  .menu button {
    display: flex; width: 100%; text-align: left; padding: 9px 10px;
    border-radius: 10px; appearance: none; border: 0; background: transparent;
    color: inherit; font: inherit; cursor: pointer; box-sizing: border-box;
  }
  .menu button:hover { background: var(--gx-panel-hover); }
  .spin {
    width: 14px; height: 14px; border-radius: 50%; flex: none;
    border: 2px solid var(--gx-line); border-top-color: var(--gx-accent);
    animation: sp 700ms linear infinite;
  }
  @keyframes sp { to { transform: rotate(360deg); } }
  .ok { color: var(--gx-ok); }
  .err { color: var(--gx-err); }
  @media (prefers-reduced-motion: reduce) {
    .pill, .menu.open { transition: none; animation: none; }
    .spin { animation: none; }
  }
  /* Single page-level button (extractable pages): floating ember
     glass pill below the site header — the hover pill is suppressed
     whenever this shows, so there is never more than one button. */
  .tab {
    position: fixed; top: 76px; right: 16px; pointer-events: auto;
    display: none; padding: 7px 14px 7px 8px; border-radius: 999px;
    background: var(--gx-panel); backdrop-filter: blur(10px);
    -webkit-backdrop-filter: blur(10px);
    border: 1px solid var(--gx-line); box-shadow: var(--gx-shadow);
    color: var(--gx-ink);
    font: 600 12.5px/1.2 system-ui, -apple-system, "Segoe UI", sans-serif;
    letter-spacing: .01em; white-space: nowrap;
    transition: background-color 120ms cubic-bezier(.23,1,.32,1), transform 120ms cubic-bezier(.23,1,.32,1);
  }
  .tab:hover { background: var(--gx-panel-hover); }
  .tab-menu { position: fixed; top: 122px; right: 16px; }
  .menu .mhead { padding: 8px 10px 10px; border-bottom: 1px solid var(--gx-line); margin-bottom: 6px; }
  .menu .mhead .t {
    display: block; font-weight: 650; font-size: 13px;
    white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
  }
  .menu .mhead .s { display: block; font-size: 11px; color: var(--gx-muted); margin-top: 3px; }
  .menu .mhead .s.err { color: var(--gx-err); white-space: normal; }
  .menu button.row { align-items: center; justify-content: space-between; gap: 12px; }
  .menu button.row .hint {
    color: var(--gx-muted); font-size: 11px; font-variant-numeric: tabular-nums;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace; flex: none;
  }
  .menu button.row .lbl { display: inline-flex; align-items: center; gap: 8px; }
  .menu button.row .dot {
    width: 6px; height: 6px; border-radius: 50%; flex: none;
    background: var(--gx-accent);
  }
  .menu .actions { display: flex; gap: 6px; padding: 6px 4px 4px; }
  .menu .actions button {
    justify-content: center; font-weight: 600; border: 1px solid var(--gx-line);
  }
  .menu .actions button.primary {
    background: var(--gx-accent);
    color: #fff; border-color: transparent;
  }
  .menu .skel { height: 34px; border-radius: 10px; margin: 4px 2px;
    background: var(--gx-panel-hover); opacity: .55; }
</style>
<div class="pill" id="pill">
  <button class="main" id="mainBtn" type="button"></button>
  <button class="more" id="moreBtn" type="button" aria-label="${T("pill.choose_source")}" style="display:none">
    <svg width="14" height="14" viewBox="0 0 10 10" fill="none" aria-hidden="true"><path d="M1.5 3.5 5 7l3.5-3.5" stroke="currentColor" stroke-width="1.5"/></svg>
  </button>
  <div class="menu" id="menu" role="menu"></div>
</div>
<button class="tab" id="tabBtn" type="button" style="display:none" aria-haspopup="menu" aria-expanded="false">
  <span class="chip"><svg width="14" height="14" viewBox="0 0 12 12" fill="none" aria-hidden="true"><path d="M6 1v7M3.2 5.4 6 8.2l2.8-2.8M1.5 10.5h9" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg></span>
  <span>${T("pill.download_video")}</span>
</button>
<div class="menu tab-menu" id="tabMenu" role="menu"></div>`;

const pillEl = shadow.querySelector("#pill") as HTMLElement;
const mainBtn = shadow.querySelector("#mainBtn") as HTMLButtonElement;
const moreBtn = shadow.querySelector("#moreBtn") as HTMLButtonElement;
const menuEl = shadow.querySelector("#menu") as HTMLElement;
const tabBtn = shadow.querySelector("#tabBtn") as HTMLElement;
const tabMenuEl = shadow.querySelector("#tabMenu") as HTMLElement;

const DOWNLOAD_ICON = `<span class="chip"><svg width="14" height="14" viewBox="0 0 12 12" fill="none" aria-hidden="true"><path d="M6 1v7M3.2 5.4 6 8.2l2.8-2.8M1.5 10.5h9" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg></span>`;
const CHECK_ICON = `<svg width="14" height="14" viewBox="0 0 12 12" fill="none" aria-hidden="true"><path d="m2 6.5 2.5 2.5L10 3.5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>`;

/** Idle label: IDM-style wording on the direct channel, brand on store. */
function idleLabel(): string {
  return `${DOWNLOAD_ICON} ${CHANNEL === "direct" ? T("pill.download_video") : "Getrix"}`;
}

function setMainLabel(html: string, cls = ""): void {
  mainBtn.innerHTML = html;
  mainBtn.className = `main ${cls}`;
}

// --- pill state ---------------------------------------------------------

let activeVideo: HTMLVideoElement | null = null;
let idleTimer: ReturnType<typeof setTimeout> | null = null;
let leaveTimer: ReturnType<typeof setTimeout> | null = null;
let visible = false;
/** While > now, the next main-button click opens the app's video tools (A8). */
let setupActionUntil = 0;

function clearTimers(): void {
  if (idleTimer) clearTimeout(idleTimer);
  if (leaveTimer) clearTimeout(leaveTimer);
  idleTimer = null;
  leaveTimer = null;
}

function armIdleHide(): void {
  clearTimers();
  // Idle hides the pill after 3s without pointer activity (spec §5).
  idleTimer = setTimeout(() => hidePill(), 3000);
}

function positionPill(): void {
  if (!activeVideo || !visible) return;
  const rect = activeVideo.getBoundingClientRect();
  const w = pillEl.offsetWidth || 120;
  const h = pillEl.offsetHeight || 32;
  const gap = 8;
  let x = rect.right - w - gap;
  let y = rect.top + gap;
  switch (settings.pillCorner) {
    case "top-left":
      x = rect.left + gap;
      break;
    case "bottom-right":
      y = rect.bottom - h - gap;
      break;
    case "bottom-left":
      x = rect.left + gap;
      y = rect.bottom - h - gap;
      break;
    default:
      break;
  }
  host.style.left = `${Math.max(0, x)}px`;
  host.style.top = `${Math.max(0, y)}px`;
}

interface SourceInfo {
  url: string;
  label: string;
}

function collectSources(video: HTMLVideoElement): SourceInfo[] {
  const out: SourceInfo[] = [];
  const seen = new Set<string>();
  const push = (url: string, label: string) => {
    if (out.length >= 10) return;
    if (!url || !isSendablePageUrl(url, location.href)) return;
    if (seen.has(url)) return;
    seen.add(url);
    out.push({ url, label });
  };
  push(video.currentSrc, T("pill.current_source"));
  push(video.src, "Source");
  [...video.querySelectorAll("source[src]")].slice(0, 10).forEach((s, i) => {
    const el = s as HTMLSourceElement;
    const type = el.type ? el.type.split(";")[0] : "";
    push(el.src, type ? `Source ${i + 1} · ${type}` : `Source ${i + 1}`);
  });
  return out;
}

const PRESETS: Array<{ id: string; label: string }> = [
  { id: "best", label: T("pill.best") },
  { id: "1080p", label: "1080p" },
  { id: "720p", label: "720p" },
  { id: "audio", label: T("pill.audio_only") },
  { id: "more", label: T("pill.more_formats") },
];

async function sendPreset(preset: string): Promise<void> {
  setMainLabel(`<span class="spin"></span> Sending`);
  mainBtn.disabled = true;
  try {
    const res = (await api.runtime.sendMessage({
      type: "pill-preset",
      pageUrl: location.href,
      preset,
    })) as { ok?: boolean; code?: string } | undefined;
    if (res?.ok) {
      // "More formats" opens the app's format picker, not a download.
      const label =
        preset === "more"
          ? `${CHECK_ICON} ${T("pill.opening_formats")}`
          : `${CHECK_ICON} Sent`;
      setMainLabel(label, "ok");
      setTimeout(() => {
        mainBtn.disabled = false;
        if (visible) setMainLabel(`${idleLabel()}`);
      }, preset === "more" ? 2000 : 1200);
    } else if (res?.code === "no_js_runtime") {
      // docs/05 §11.3: say what to do instead of failing silently —
      // and make the hint actionable: clicking while it shows opens
      // the app's video tools (A8).
      setupActionUntil = Date.now() + 8000;
      setMainLabel(T("pill.setup_tools"), "err");
      mainBtn.disabled = false;
      setTimeout(() => {
        if (Date.now() >= setupActionUntil) {
          setupActionUntil = 0;
          if (visible) setMainLabel(`${idleLabel()}`);
          armIdleHide();
        }
      }, 8200);
    } else {
      throw new Error("not sent");
    }
  } catch {
    setMainLabel(`✕ Not sent`, "err");
    setTimeout(() => {
      mainBtn.disabled = false;
      if (visible) setMainLabel(`${idleLabel()}`);
    }, 1600);
  }
  // Hold the pill while the actionable setup hint is showing (A8).
  if (setupActionUntil <= Date.now()) armIdleHide();
}

function showPill(video: HTMLVideoElement): void {
  if (!pillAllowed()) return;
  ensureHost();
  // YouTube homepage/search/channel: no button at all — there is no
  // single video to download (sidebar thumbnails included).
  if (isYouTubeNonVideoPage(location.href)) return;
  // One button per page: when the page-level tab is (or is about to
  // be) the entry point, never also show the hover pill — that was
  // the duplicate "Download video" over player + sidebar.
  if (CHANNEL === "direct" && (pageSupport === "yes" || isAllowlisted(location.href))) {
    return;
  }
  setupActionUntil = 0;
  // Player pill (docs/05 §11.2): on yt-dlp-extractable pages the pill
  // sends the PAGE URL + preset; the app probes and opens the format
  // menu. Support comes from the page-level check (§11.5) with the
  // bundled short list as an instant fallback while it resolves.
  // Store channel never gets here on YouTube (exclude_matches), and
  // its allowlist has no YouTube hosts either.
  const sitePill =
    CHANNEL === "direct" && (pageSupport === "yes" || isAllowlisted(location.href));
  const sources = sitePill ? [] : collectSources(video);
  if (!sitePill && sources.length === 0) return;
  if (
    settings.pillMinDurationSec > 0 &&
    Number.isFinite(video.duration) &&
    video.duration < settings.pillMinDurationSec
  ) {
    return;
  }
  const rect = video.getBoundingClientRect();
  if (rect.width < 140 || rect.height < 80) return;

  activeVideo = video;
  setMainLabel(`${idleLabel()}`);
  menuEl.classList.remove("open");
  menuEl.innerHTML = "";
  if (sitePill) {
    moreBtn.style.display = "";
    for (const preset of PRESETS) {
      const b = document.createElement("button");
      b.type = "button";
      b.textContent = preset.label;
      b.addEventListener("click", (e) => {
        if (!e.isTrusted) return; // synthetic page events never act
        e.stopPropagation();
        menuEl.classList.remove("open");
        void sendPreset(preset.id);
      });
      menuEl.appendChild(b);
    }
  } else if (sources.length > 1) {
    moreBtn.style.display = "";
    for (const src of sources) {
      const b = document.createElement("button");
      b.type = "button";
      b.textContent = src.label;
      b.addEventListener("click", (e) => {
        if (!e.isTrusted) return;
        e.stopPropagation();
        menuEl.classList.remove("open");
        void sendUrl(src.url);
      });
      menuEl.appendChild(b);
    }
  } else {
    moreBtn.style.display = "none";
  }

  if (matchMedia("(prefers-reduced-motion: reduce)").matches) {
    pillEl.classList.add("no-motion");
  }
  visible = true;
  pillEl.classList.add("show");
  positionPill();
  armIdleHide();
}

function hidePill(): void {
  visible = false;
  activeVideo = null;
  menuEl.classList.remove("open");
  pillEl.classList.remove("show");
  clearTimers();
}

async function sendUrl(url: string): Promise<void> {
  setMainLabel(`<span class="spin"></span> Sending`);
  mainBtn.disabled = true;
  try {
    const res = (await api.runtime.sendMessage({
      type: "pill-download",
      url,
      pageUrl: location.href,
    })) as { ok?: boolean } | undefined;
    if (res?.ok) {
      setMainLabel(`${CHECK_ICON} Sent`, "ok");
      setTimeout(() => {
        mainBtn.disabled = false;
        if (visible) setMainLabel(`${idleLabel()}`);
      }, 1200);
    } else {
      throw new Error("not sent");
    }
  } catch {
    setMainLabel(`✕ Not sent`, "err");
    setTimeout(() => {
      mainBtn.disabled = false;
      if (visible) setMainLabel(`${idleLabel()}`);
    }, 1600);
  }
  armIdleHide();
}

mainBtn.addEventListener("click", (e) => {
  if (!e.isTrusted) return;
  e.stopPropagation();
  // A8: while the setup hint is showing, a click opens the app's
  // video tools instead of firing the normal download action.
  if (setupActionUntil > Date.now()) {
    setupActionUntil = 0;
    void api.runtime.sendMessage({ type: "open-media-route" }).catch(() => undefined);
    setMainLabel(idleLabel());
    armIdleHide();
    return;
  }
  if (!activeVideo) return;
  if (
    CHANNEL === "direct" &&
    (pageSupport === "yes" || isAllowlisted(location.href))
  ) {
    // IDM moment: live yt-dlp probe → format menu (docs/05 §11.5).
    void openFormatMenu("pill");
    return;
  }
  const sources = collectSources(activeVideo);
  const first = sources[0];
  if (first) void sendUrl(first.url);
});
moreBtn.addEventListener("click", (e) => {
  if (!e.isTrusted) return;
  e.stopPropagation();
  menuEl.classList.toggle("open");
});
pillEl.addEventListener("pointerenter", () => {
  clearTimers();
  armIdleHide();
});
pillEl.addEventListener("pointerleave", () => {
  clearTimers();
  leaveTimer = setTimeout(() => hidePill(), 350);
});

// --- video observation --------------------------------------------------

const observed = new WeakSet<Element>();
const reported = new Set<string>();

function reportMedia(el: HTMLMediaElement, kind: "video" | "audio"): void {
  const url = el.currentSrc || el.src;
  if (!url || !isSendablePageUrl(url, location.href)) return;
  if (reported.has(url) || reported.size >= 200) return;
  reported.add(url);
  try {
    const r = api.runtime.sendMessage({
      type: "media-found",
      items: [{ url, kind, pageUrl: location.href }],
    });
    if (r && typeof r.catch === "function") r.catch(() => undefined);
  } catch {
    /* background asleep — webRequest detection still covers it */
  }
}

function observeMedia(el: HTMLMediaElement): void {
  if (observed.has(el)) return;
  observed.add(el);
  const kind = el.tagName === "VIDEO" ? "video" : "audio";
  el.addEventListener("loadedmetadata", () => reportMedia(el, kind));
  el.addEventListener("playing", () => reportMedia(el, kind));
  if (kind === "video") {
    const video = el as HTMLVideoElement;
    video.addEventListener("pointerenter", (e) => {
      if (!e.isTrusted) return;
      clearTimers();
      showPill(video);
    });
    video.addEventListener("pointermove", () => {
      if (visible && activeVideo === video) {
        positionPill();
        armIdleHide();
      }
    });
    video.addEventListener("pointerleave", () => {
      clearTimers();
      leaveTimer = setTimeout(() => {
        if (activeVideo === video) hidePill();
      }, 350);
    });
  }
}

function scanRoot(root: Document | ShadowRoot): void {
  [...root.querySelectorAll("video, audio")].slice(0, 100).forEach((el) => {
    observeMedia(el as HTMLMediaElement);
    const sr = (el as Element).shadowRoot;
    if (sr) watchRoot(sr);
  });
}

const watchedRoots = new WeakSet<object>();
function watchRoot(root: Document | ShadowRoot): void {
  if (watchedRoots.has(root)) return;
  watchedRoots.add(root);
  const mo = new MutationObserver((mutations) => {
    let budget = 200; // bound work per mutation batch (audit low)
    for (const m of mutations) {
      if (budget <= 0) break;
      m.addedNodes.forEach((node) => {
        if (budget-- <= 0) return;
        if (node.nodeType !== 1) return;
        const el = node as Element;
        if (el.tagName === "VIDEO" || el.tagName === "AUDIO") {
          observeMedia(el as HTMLMediaElement);
        }
        scanRoot(el.getRootNode() as ShadowRoot);
        [...(el.querySelectorAll?.("video, audio") ?? [])]
          .slice(0, 50)
          .forEach((v) => observeMedia(v as HTMLMediaElement));
        if (el.shadowRoot) watchRoot(el.shadowRoot);
      });
    }
  });
  mo.observe(root, { childList: true, subtree: true });
}

scanRoot(document);
watchRoot(document);

// Reposition while scrolling; hide when the video leaves the viewport.
addEventListener(
  "scroll",
  () => {
    if (!visible || !activeVideo) return;
    if (!activeVideo.isConnected) {
      hidePill();
      return;
    }
    const r = activeVideo.getBoundingClientRect();
    if (r.bottom < 0 || r.top > innerHeight) {
      hidePill();
      return;
    }
    positionPill();
  },
  { passive: true, capture: true },
);
addEventListener("resize", () => positionPill(), { passive: true });

// --- Alt-click bypass ---------------------------------------------------

document.addEventListener(
  "click",
  (e) => {
    if (!e.isTrusted || !e.altKey) return;
    const target = e.target as Element | null;
    const a = target?.closest?.("a[href]") as HTMLAnchorElement | null;
    if (!a) return;
    try {
      const r = api.runtime.sendMessage({
        type: "alt-bypass",
        url: a.href,
      });
      if (r && typeof r.catch === "function") r.catch(() => undefined);
    } catch {
      /* background asleep */
    }
  },
  true,
);

// --- settings -----------------------------------------------------------

void (async () => {
  wireSettingsListener();
  settings = await loadSettings();
  await ensureExtLanguage(settings.language);
  refreshSiteDisabled();
  syncTab();
  void evaluateSupport();
  onSettingsChanged((s) => {
    settings = s;
    void ensureExtLanguage(s.language);
    refreshSiteDisabled();
    if (!pillAllowed()) hidePill();
    syncTab();
    queueSupportEval();
  });
})();

// --- page support + corner tab (docs/05 §11.5) -------------------------

type PageSupport = "unknown" | "yes" | "no";
let pageSupport: PageSupport = "unknown";
let supportToken = 0;
let evalTimer: ReturnType<typeof setTimeout> | null = null;

/** Local signals that the page is worth a live yt-dlp check. */
function hasMediaSignals(): boolean {
  if (document.querySelector("video, audio")) return true;
  if (
    document.querySelector(
      'meta[property="og:video"], meta[property="og:video:url"], meta[name="twitter:player"]',
    )
  ) {
    return true;
  }
  for (const s of [...document.querySelectorAll('script[type="application/ld+json"]')].slice(0, 20)) {
    if ((s.textContent ?? "").slice(0, 65_536).includes("VideoObject")) return true;
  }
  return false;
}

function syncTab(): void {
  const show =
    CHANNEL === "direct" &&
    pillAllowed() &&
    pageSupport === "yes" &&
    !isYouTubeNonVideoPage(location.href);
  if (show) ensureHost();
  tabBtn.style.display = show ? "inline-flex" : "none";
  if (show) positionTab();
  if (show && visible) hidePill();
  if (!show) {
    tabMenuEl.classList.remove("open");
    tabBtn.setAttribute("aria-expanded", "false");
  }
}

async function evaluateSupport(): Promise<void> {
  // Bundled allowlist answers locally in both channels — no app
  // contact, no fetch of the visited page.
  if (isAllowlisted(location.href) && !isYouTubeNonVideoPage(location.href)) {
    pageSupport = "yes";
    syncTab();
    return;
  }
  if (isYouTubeNonVideoPage(location.href)) {
    pageSupport = "no";
    syncTab();
    return;
  }
  // Automatic live probing is opt-in (finding 16): without it the
  // app never fetches a page the user merely visited. The hover
  // pill still offers direct sources, and clicking it probes.
  if (
    CHANNEL !== "direct" ||
    !settings.autoProbeEnabled ||
    !pillAllowed() ||
    isPrivateHost(location.hostname) ||
    !hasMediaSignals()
  ) {
    pageSupport = "no";
    syncTab();
    return;
  }
  const token = ++supportToken;
  try {
    const r = (await api.runtime.sendMessage({
      type: "page-supported",
      url: location.href,
      live: true,
    })) as { supported?: boolean } | undefined;
    if (token !== supportToken) return;
    pageSupport = r?.supported ? "yes" : "no";
  } catch {
    if (token !== supportToken) return;
    pageSupport = "no";
  }
  syncTab();
}

let lastEvalUrl = "";
function queueSupportEval(): void {
  if (location.href === lastEvalUrl && pageSupport !== "unknown") return;
  lastEvalUrl = location.href;
  tabMenuEl.classList.remove("open");
  tabBtn.setAttribute("aria-expanded", "false");
  hidePill();
  if (evalTimer) clearTimeout(evalTimer);
  evalTimer = setTimeout(() => {
    pageSupport = "unknown";
    syncTab();
    void evaluateSupport();
  }, 800);
}

// SPA navigations (pushState/popstate) re-run the support check.
{
  const wrap = (name: "pushState" | "replaceState"): void => {
    const orig = history[name];
    history[name] = function (this: History, ...args: Parameters<History["pushState"]>) {
      const ret = orig.apply(this, args);
      queueSupportEval();
      return ret;
    } as History["pushState"];
  };
  wrap("pushState");
  wrap("replaceState");
  addEventListener("popstate", queueSupportEval);
}

// --- player anchoring ---------------------------------------------------
// The page-level button sits ON the video player (top-right inside
// it), following scroll/resize/fullscreen — not in a far screen
// corner. Non-player pages keep the corner fallback.

function playerRect(): DOMRect | null {
  // Priority order, first valid wins. RDP/DevTools measured on YouTube:
  // #movie_player rect is the visible player box (top 68), while the
  // <video> rect is transformed above it (top -304) and ytd-player
  // extends under the masthead — largest-area selection picked those
  // and floated the button over YouTube's search bar.
  const candidates = [
    document.querySelector("#movie_player"),
    document.querySelector(".html5-video-player"),
    document.querySelector("ytd-player"),
    ...document.querySelectorAll("video"),
  ];
  for (const el of candidates) {
    if (!el) continue;
    const r = el.getBoundingClientRect();
    if (r.width < 240 || r.height < 135 || r.bottom < 60) continue;
    return r;
  }
  return null;
}

function positionTab(): void {
  if (tabBtn.style.display === "none") return;
  const rect = playerRect();
  const onPlayer =
    rect && rect.bottom > 60 && rect.top < innerHeight - 40 && rect.right > 80;
  if (onPlayer && rect) {
    const top = Math.max(8, rect.top + 12);
    const right = Math.max(8, innerWidth - rect.right + 12);
    tabBtn.style.top = `${top}px`;
    tabBtn.style.right = `${right}px`;
    tabMenuEl.style.top = `${top + 46}px`;
    tabMenuEl.style.right = `${right}px`;
  } else if (isYouTubeVideoPage(location.href)) {
    // Player scrolled away: hide rather than float over unrelated UI.
    tabBtn.style.display = "none";
    tabMenuEl.classList.remove("open");
  } else {
    tabBtn.style.top = "76px";
    tabBtn.style.right = "16px";
    tabMenuEl.style.top = "122px";
    tabMenuEl.style.right = "16px";
  }
}

addEventListener("scroll", () => positionTab(), { passive: true, capture: true });
addEventListener("resize", () => positionTab(), { passive: true });
document.addEventListener("fullscreenchange", () => positionTab());
// SPA player swaps / theatre mode: cheap periodic re-anchor.
setInterval(() => {
  if (pageSupport === "yes" && pillAllowed()) {
    if (tabBtn.style.display === "none" && !isYouTubeNonVideoPage(location.href)) {
      tabBtn.style.display = "inline-flex";
    }
    positionTab();
  }
}, 700);

// --- probe-driven format menu (docs/05 §11.5) --------------------------

let probing = false;

function menuHead(menu: HTMLElement, title: string, sub: string, err = false): void {
  const head = document.createElement("div");
  head.className = "mhead";
  const t = document.createElement("span");
  t.className = "t";
  t.textContent = title;
  const s = document.createElement("span");
  s.className = err ? "s err" : "s";
  s.textContent = sub;
  head.append(t, s);
  menu.appendChild(head);
}

function appendErrorActions(
  menu: HTMLElement,
  anchor: "pill" | "tab",
  view: ReturnType<typeof probeErrorView>,
): void {
  const wrap = document.createElement("div");
  wrap.className = "actions";
  if (view.retryable) {
    const retry = document.createElement("button");
    retry.type = "button";
    retry.className = "primary";
    retry.textContent = T("pill.retry");
    retry.addEventListener("click", (ev) => {
      if (!ev.isTrusted) return;
      ev.stopPropagation();
      void openFormatMenu(anchor);
    });
    wrap.appendChild(retry);
  }
  if (view.openApp) {
    const open = document.createElement("button");
    open.type = "button";
    open.textContent = T("pill.open_getrix");
    open.addEventListener("click", (ev) => {
      if (!ev.isTrusted) return;
      ev.stopPropagation();
      menu.classList.remove("open");
      void api.runtime
        .sendMessage({ type: "open-media-route", url: location.href })
        .catch(() => undefined);
    });
    wrap.appendChild(open);
  }
  if (wrap.childElementCount) menu.appendChild(wrap);
}

/** A6: "Download playlist (N)" row on playlist pages (docs/05 §11.2). */
function appendPlaylistRow(menu: HTMLElement): void {
  if (!isPlaylistPage(location.href)) return;
  const n = countPlaylistVideos(document);
  if (n < 1) return;
  const b = document.createElement("button");
  b.type = "button";
  b.className = "row";
  const label = document.createElement("span");
  label.className = "lbl";
  label.textContent = T("pill.download_playlist");
  b.appendChild(label);
  const hint = document.createElement("span");
  hint.className = "hint";
  hint.textContent = String(n);
  b.appendChild(hint);
  b.addEventListener("click", (ev) => {
    if (!ev.isTrusted) return;
    ev.stopPropagation();
    menu.classList.remove("open");
    void api.runtime
      .sendMessage({ type: "pill-playlist" })
      .catch(() => undefined);
  });
  menu.appendChild(b);
}

async function openFormatMenu(anchor: "pill" | "tab"): Promise<void> {
  if (probing) return;
  probing = true;
  const menu = anchor === "tab" ? tabMenuEl : menuEl;
  const inv = anchor === "tab" ? tabBtn : mainBtn;
  const prevHtml = inv.innerHTML;
  inv.innerHTML = `<span class="spin"></span><span>${T("pill.fetching")}</span>`;
  inv.setAttribute("disabled", "");
  if (anchor === "tab") tabBtn.setAttribute("aria-expanded", "true");
  menu.innerHTML = "";
  menu.classList.add("open");
  menuHead(menu, T("pill.fetching"), `yt-dlp · ${location.hostname}`);
  for (let i = 0; i < 3; i++) {
    const sk = document.createElement("div");
    sk.className = "skel";
    menu.appendChild(sk);
  }
  const t0 = Date.now();
  const pageAtStart = location.href;
  try {
    const r = (await api.runtime.sendMessage({
      type: "pill-probe",
      pageUrl: pageAtStart,
    })) as
      | { ok?: boolean; code?: string; message?: string; probe?: ProbeInfo }
      | undefined;
    if (location.href !== pageAtStart) return; // SPA moved on; drop stale menu
    menu.innerHTML = "";
    if (!r?.ok) {
      const view = probeErrorView(r?.code, r?.message);
      menuHead(menu, view.title, view.detail, true);
      appendErrorActions(menu, anchor, view);
      appendPlaylistRow(menu);
    } else {
      const probe = r.probe ?? null;
      const secs = ((Date.now() - t0) / 1000).toFixed(1);
      menuHead(
        menu,
        probe?.title?.trim() || document.title || location.hostname,
        `${probe?.extractor ?? location.hostname} · yt-dlp · ${secs}s`,
      );
      for (const row of buildMenuRows(probe)) {
        const b = document.createElement("button");
        b.type = "button";
        b.className = "row";
        b.setAttribute("role", "menuitem");
        const label = document.createElement("span");
        label.className = "lbl";
        const dot = document.createElement("span");
        dot.className = "dot";
        label.append(dot, document.createTextNode(row.label));
        b.appendChild(label);
        if (row.hint) {
          const hint = document.createElement("span");
          hint.className = "hint";
          hint.textContent = row.hint;
          b.appendChild(hint);
        }
        b.addEventListener("click", (ev) => {
          if (!ev.isTrusted) return;
          ev.stopPropagation();
          menu.classList.remove("open");
          tabBtn.setAttribute("aria-expanded", "false");
          void sendPreset(row.preset);
        });
        menu.appendChild(b);
      }
      appendPlaylistRow(menu);
    }
    menu.classList.add("open");
    menu.querySelector<HTMLButtonElement>("button.row, .actions button")?.focus();
  } catch {
    menu.innerHTML = "";
    const view = probeErrorView("app_unreachable");
    menuHead(menu, view.title, view.detail, true);
    appendErrorActions(menu, anchor, view);
    appendPlaylistRow(menu);
    menu.classList.add("open");
  } finally {
    probing = false;
    inv.innerHTML = prevHtml;
    inv.removeAttribute("disabled");
    if (anchor === "pill") armIdleHide();
  }
}

function closeMenus(): void {
  menuEl.classList.remove("open");
  tabMenuEl.classList.remove("open");
  tabBtn.setAttribute("aria-expanded", "false");
}
document.addEventListener("pointerdown", (e) => {
  if (e.composedPath().includes(host)) return;
  closeMenus();
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") closeMenus();
});

tabBtn.addEventListener("click", (e) => {
  if (!e.isTrusted) return;
  e.stopPropagation();
  if (tabMenuEl.classList.contains("open")) {
    closeMenus();
    return;
  }
  void openFormatMenu("tab");
});
tabBtn.addEventListener("pointerenter", () => clearTimers());
tabMenuEl.addEventListener("pointerenter", () => clearTimers());
tabMenuEl.addEventListener("pointerleave", () => {
  clearTimers();
  leaveTimer = setTimeout(() => tabMenuEl.classList.remove("open"), 350);
});
