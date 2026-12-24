// Download-all picker (docs/05 section 5): page links with lazy
// probed sizes, type chips, same-domain/min-size filters, dedupe,
// select all/none/invert, plus the detected-media list.

import {
  api,
  executeInTab,
  permissionsContains,
  tabsCreate,
} from "../shared/platform";
import {
  addBatch,
  addDownload,
  mediaRouteUrl,
  NmRequestError,
} from "../shared/protocol";
import {
  loadSettings,
  currentSettings,
} from "../shared/settings";
import { ensureExtLanguage, extT } from "../shared/i18n";
import { buildHeaders, trimReferrer } from "../shared/headers";
import { isSendablePageUrl, sameSite } from "../shared/urlSafety";
import {
  basename,
  classifyLink,
  formatBytes,
  hostOf,
} from "../shared/filters";
import { isVideoUrl } from "../shared/playlist";
import type {
  LinkKind,
  MediaItem,
  PageLink,
} from "../shared/types";

const $ = (id: string) => document.getElementById(id)!;
let lang = "en";

function T(key: string): string {
  return extT(lang, key);
}

function applyLanguage(): void {
  document.title = T("pick.title");
  document.querySelectorAll<HTMLElement>("[data-i18n]").forEach((el) => {
    const key = el.getAttribute("data-i18n");
    if (key) el.textContent = T(key);
  });
  document.querySelectorAll<HTMLElement>("[data-i18n-aria]").forEach((el) => {
    const key = el.getAttribute("data-i18n-aria");
    if (key) el.setAttribute("aria-label", T(key));
  });
  document.querySelectorAll<HTMLElement>("[data-i18n-placeholder]").forEach((el) => {
    const key = el.getAttribute("data-i18n-placeholder");
    if (key) el.setAttribute("placeholder", T(key));
  });
}

interface RawLink {
  url: string;
  text: string;
}

interface Collected {
  pageUrl: string;
  links: RawLink[];
}

/** Self-contained page collector (runs via scripting.executeScript). */
function collectPageLinks(): Collected {
  const out: RawLink[] = [];
  for (const a of document.querySelectorAll("a[href]")) {
    if (out.length >= 2000) break; // hard cap (C-16)
    const el = a as HTMLAnchorElement;
    const href = el.href;
    if (!href.startsWith("http://") && !href.startsWith("https://")) continue;
    out.push({ url: href, text: (el.textContent || "").trim().slice(0, 80) });
  }
  return { pageUrl: location.href, links: out };
}

const KIND_LABEL: Record<LinkKind, string> = {
  video: "video",
  audio: "audio",
  image: "img",
  archive: "zip",
  document: "doc",
  executable: "app",
  other: "file",
};

let tabId = -1;
let mode: "links" | "media" = "links";
let pageUrl = "";
let links: PageLink[] = [];
let media: MediaItem[] = [];
const selected = new Set<string>();
let kindFilter: LinkKind | "all" = "all";

const params = new URLSearchParams(location.search);
tabId = Number.parseInt(params.get("tab") ?? "-1", 10);
const pageSupported = params.get("supported") === "1";
mode = params.get("mode") === "media" ? "media" : "links";
const videosOnly = params.get("videos") === "1";

function displayName(url: string, text: string): string {
  try {
    const name = basename(new URL(url).pathname);
    return name && name !== "/" ? name : text || hostOf(url);
  } catch {
    return text || "file";
  }
}

function visibleLinks(): PageLink[] {
  const q = ($("filterText") as HTMLInputElement).value.trim().toLowerCase();
  const sameDomainOnly = ($("sameDomain") as HTMLInputElement).checked;
  const dedupe = ($("dedupeToggle") as HTMLInputElement).checked;
  const minSize = Number.parseInt(($("minSize") as HTMLSelectElement).value, 10);
  const pageHost = hostOf(pageUrl);
  const seen = new Set<string>();
  const out: PageLink[] = [];
  for (const l of links) {
    if (dedupe) {
      if (seen.has(l.url)) continue;
      seen.add(l.url);
    }
    if (kindFilter !== "all" && l.kind !== kindFilter) continue;
    if (sameDomainOnly && l.sameDomain !== true && hostOf(l.url) !== pageHost) continue;
    if (minSize > 0 && l.size !== undefined && l.size < minSize) continue;
    if (q && !l.url.toLowerCase().includes(q) && !l.text.toLowerCase().includes(q)) continue;
    out.push(l);
  }
  return out;
}

function visibleMedia(): MediaItem[] {
  const q = ($("filterText") as HTMLInputElement).value.trim().toLowerCase();
  return media.filter(
    (m) => !q || m.url.toLowerCase().includes(q),
  );
}

function selectedVisibleCount(): number {
  const list = mode === "links" ? visibleLinks() : visibleMedia();
  return list.filter((i) => selected.has(i.url)).length;
}

function updateSummary(): void {
  const list = mode === "links" ? visibleLinks() : visibleMedia();
  const chosen = list.filter((i) => selected.has(i.url));
  let total: number | undefined;
  let known = 0;
  for (const i of chosen) {
    const s = (i as PageLink).size;
    if (s !== undefined) {
      total = (total ?? 0) + s;
      known++;
    }
  }
  const sizeText =
    total === undefined
      ? ""
      : ` · ${formatBytes(total)}${known < chosen.length ? " (partial)" : ""}`;
  $("selSummary").textContent = T("pick.selected_n").replace("{n}", String(chosen.length)) + sizeText;
  ($("downloadBtn") as HTMLButtonElement).disabled = chosen.length === 0;
  ($("downloadBtn") as HTMLButtonElement).textContent =
    chosen.length > 0 ? `Download ${chosen.length} file${chosen.length === 1 ? "" : "s"}` : "Download";
}

function renderChips(): void {
  const wrap = $("kindChips");
  wrap.innerHTML = "";
  if (mode !== "links") return;
  const kinds = new Map<LinkKind, number>();
  for (const l of links) kinds.set(l.kind, (kinds.get(l.kind) ?? 0) + 1);
  const mk = (value: LinkKind | "all", label: string) => {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "chip";
    b.textContent = label;
    b.setAttribute("aria-pressed", String(kindFilter === value));
    b.addEventListener("click", () => {
      kindFilter = value;
      renderChips();
      renderRows();
    });
    wrap.appendChild(b);
  };
  mk("all", `All (${links.length})`);
  for (const [kind, n] of [...kinds.entries()].sort()) {
    mk(kind, `${kind} (${n})`);
  }
}

function makeRow(opts: {
  url: string;
  kindLabel: string;
  name: string;
  sub: string;
  size?: number;
  disabled?: boolean;
  stream?: boolean;
}): HTMLElement {
  const row = document.createElement("div");
  row.className = `link-row${opts.stream ? " stream" : ""}`;
  row.dataset.url = opts.url;

  const cb = document.createElement("input");
  cb.type = "checkbox";
  cb.checked = selected.has(opts.url);
  cb.disabled = !!opts.disabled;
  cb.setAttribute("aria-label", `Select ${opts.name}`);
  cb.addEventListener("change", () => {
    if (cb.checked) selected.add(opts.url);
    else selected.delete(opts.url);
    updateSummary();
  });

  const kind = document.createElement("span");
  kind.className = "kind";
  kind.textContent = opts.kindLabel;

  const meta = document.createElement("div");
  meta.className = "meta";
  const name = document.createElement("div");
  name.className = "name";
  name.textContent = opts.name;
  name.title = hostOf(opts.url); // never tooltip a signed URL
  const sub = document.createElement("div");
  sub.className = "url mono";
  sub.textContent = opts.sub;
  meta.append(name, sub);

  const size = document.createElement("span");
  size.className = "size";
  size.dataset.sizeFor = opts.url;
  size.textContent = opts.stream ? "stream" : formatBytes(opts.size);

  row.append(cb, kind, meta, size);
  return row;
}

function renderRows(): void {
  const wrap = $("rows");
  wrap.innerHTML = "";
  const empty = $("emptyNote");
  if (mode === "links") {
    const vis = visibleLinks();
    for (const l of vis) {
      wrap.appendChild(
        makeRow({
          url: l.url,
          kindLabel: KIND_LABEL[l.kind],
          name: displayName(l.url, l.text),
          sub: hostOf(l.url),
          size: l.size,
        }),
      );
    }
    empty.textContent =
      vis.length === 0 ? T(videosOnly ? "pick.videos_none" : "pick.no_links") : "";
  } else {
    const vis = visibleMedia();
    for (const m of vis) {
      const stream = m.kind === "stream";
      wrap.appendChild(
        makeRow({
          url: m.url,
          kindLabel: stream ? "stream" : m.kind === "file" ? "file" : KIND_LABEL[m.kind as LinkKind] ?? "file",
          name: displayName(m.url, m.title ?? ""),
          sub: stream
            ? T("pick.streaming")
            : hostOf(m.url),
          size: m.size,
          disabled: stream,
          stream,
        }),
      );
    }
    empty.textContent =
      vis.length === 0
        ? "No media detected on this tab yet. Play a video or reload the page, then reopen the picker."
        : "";
  }
  empty.classList.toggle("hidden", empty.textContent === "");
  updateSummary();
}

function setMode(next: "links" | "media"): void {
  mode = next;
  $("modeLinks").setAttribute("aria-pressed", String(mode === "links"));
  $("modeMedia").setAttribute("aria-pressed", String(mode === "media"));
  $("pickerTitle").textContent =
    mode === "links" ? T("pick.download_all") : T("pick.grab_media");
  renderChips();
  renderRows();
}

// --- lazy size probing ---------------------------------------------------

async function probeOne(url: string): Promise<number | undefined> {
  try {
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), 4000);
    // No credentials/referrer, and never follow a redirect: a
    // public link must not bounce the picker onto a LAN target.
    const res = await fetch(url, {
      method: "HEAD",
      signal: ctrl.signal,
      credentials: "omit",
      referrerPolicy: "no-referrer",
      redirect: "manual",
    });
    clearTimeout(timer);
    if (!res.ok) return undefined; // 404 length is not a size (C-16)
    const len = res.headers.get("content-length");
    const n = len ? Number.parseInt(len, 10) : NaN;
    return Number.isFinite(n) ? n : undefined;
  } catch {
    return undefined;
  }
}

async function probeSizes(): Promise<void> {
  // Audit low: auto-HEAD is bounded hard — visible, deduped,
  // same-site only (cross-site hosts learn nothing from merely
  // opening the picker), max 50, low concurrency below.
  const visible = new Set(visibleLinks().map((l) => l.url));
  const queue = [...new Set(
    links
      .filter(
        (l) =>
          l.size === undefined &&
          visible.has(l.url) &&
          isSendablePageUrl(l.url, pageUrl) &&
          sameSite(l.url, pageUrl),
      )
      .map((l) => l.url),
  )].slice(0, 50);
  if (queue.length === 0) return;
  let idx = 0;
  const workers = Array.from({ length: 3 }, async () => {
    while (idx < queue.length) {
      const url = queue[idx++]!;
      const size = await probeOne(url);
      const link = links.find((l) => l.url === url);
      if (link) link.size = size;
      const cell = document.querySelector<HTMLElement>(
        `[data-size-for="${CSS.escape(url)}"]`,
      );
      if (cell) cell.textContent = formatBytes(size);
    }
  });
  await Promise.all(workers);
  $("probeNote").textContent = T("pick.sizes_done");
  updateSummary();
}

// --- sending --------------------------------------------------------------

async function sendSelected(): Promise<void> {
  const btn = $("downloadBtn") as HTMLButtonElement;
  const line = $("progressLine");
  const settings = currentSettings();
  const sendCookies =
    settings.sendCookies &&
    (await permissionsContains({ permissions: ["cookies"] }).catch(() => false));

  const items: Array<{ url: string; pageUrl?: string }> = (
    mode === "links"
      ? visibleLinks().filter((l) => selected.has(l.url))
      : visibleMedia().filter((m) => selected.has(m.url) && m.kind !== "stream")
  )
    // Page-derived sends: scheme/private guard (finding 19).
    .filter((i) => isSendablePageUrl(i.url, ("pageUrl" in i ? i.pageUrl : undefined) || pageUrl))
    .slice(0, 500);

  btn.disabled = true;
  let done = 0;
  let failed = 0;
  const note = () =>
    (line.textContent = `Sending ${done + failed}/${items.length}…`);

  try {
    if (!sendCookies && mode === "links") {
      note();
      // UA + referer like other send paths (C-21); no shared
      // filename, desktop probes Content-Disposition (C-08).
      const headers = await buildHeaders(pageUrl || items[0]!.url, {
        referer: pageUrl || undefined,
        initiator: pageUrl || undefined,
        settings: { ...settings, sendCookies: false },
      });
      const res = await addBatch(
        items.map((i) => i.url),
        {
          referer: trimReferrer(pageUrl || undefined, items[0]!.url),
          headers: Object.keys(headers).length ? headers : undefined,
        },
        30000,
      );
      done = res.added.length;
      failed = res.failed.length;
    } else {
      let idx = 0;
      const workers = Array.from({ length: 3 }, async () => {
        while (idx < items.length) {
          const item = items[idx++]!;
          try {
            const referer = item.pageUrl || pageUrl || undefined;
            const headers = await buildHeaders(item.url, {
              referer,
              initiator: referer,
              settings,
            });
            await addDownload(
              {
                url: item.url,
                // No filename guess (C-08): desktop probes it.
                referer: trimReferrer(referer, item.url),
                headers: Object.keys(headers).length ? headers : undefined,
              },
              10000,
            );
            done++;
          } catch {
            failed++;
          }
          note();
        }
      });
      await Promise.all(workers);
    }
    line.textContent =
      failed === 0
        ? `Sent ${done} to Getrix.`
        : `Sent ${done}, ${failed} failed — check Getrix for details.`;
  } catch (e) {
    line.textContent =
      e instanceof NmRequestError && e.code === "app_unreachable"
        ? T("pick.unreachable")
        : `Sending failed: ${e instanceof Error ? e.message : String(e)}`;
  } finally {
    btn.disabled = false;
    updateSummary();
  }
}

// --- init -----------------------------------------------------------------

async function init(): Promise<void> {
  await loadSettings();
  lang = currentSettings().language || "en";
  await ensureExtLanguage(lang);
  applyLanguage();
  $("modeLinks").addEventListener("click", () => setMode("links"));
  $("modeMedia").addEventListener("click", () => setMode("media"));
  $("filterText").addEventListener("input", renderRows);
  $("sameDomain").addEventListener("change", renderRows);
  $("dedupeToggle").addEventListener("change", renderRows);
  $("minSize").addEventListener("change", renderRows);
  $("downloadBtn").addEventListener("click", () => void sendSelected());
  $("closeBtn").addEventListener("click", () => window.close());

  $("selAll").addEventListener("click", () => {
    const list = mode === "links" ? visibleLinks() : visibleMedia();
    for (const i of list) {
      if (mode === "media" && (i as MediaItem).kind === "stream") continue;
      selected.add(i.url);
    }
    renderRows();
  });
  $("selNone").addEventListener("click", () => {
    selected.clear();
    renderRows();
  });
  $("selInvert").addEventListener("click", () => {
    const list = mode === "links" ? visibleLinks() : visibleMedia();
    for (const i of list) {
      if (selected.has(i.url)) selected.delete(i.url);
      else selected.add(i.url);
    }
    renderRows();
  });

  if (tabId < 0) {
    $("emptyNote").textContent = T("pick.no_tab");
    $("emptyNote").classList.remove("hidden");
    return;
  }

  let collected: Collected | null = null;
  try {
    collected = await executeInTab<Collected>(tabId, collectPageLinks);
  } catch {
    // C-04: injection failure is an explicit error, not empty list.
    $("emptyNote").textContent =
      "Getrix cannot read this page (restricted page or missing site access).";
    $("emptyNote").classList.remove("hidden");
  }
  if (collected) {
    pageUrl = collected.pageUrl;
    $("pageUrl").textContent = trimReferrer(pageUrl, pageUrl) ?? hostOf(pageUrl);
    const pageHost = hostOf(pageUrl);
    links = collected.links
      .filter((l) => isSendablePageUrl(l.url, pageUrl))
      .slice(0, 2000)
      .map((l) => ({
      url: l.url,
      text: l.text,
      kind: classifyLink(l.url),
      sameDomain: hostOf(l.url) === pageHost,
    }));
    // A6: playlist/channel entry points pre-scope the list to videos.
    if (videosOnly) links = links.filter((l) => isVideoUrl(l.url));
    for (const l of links) selected.add(l.url);
  }

  try {
    const found = (await api.runtime.sendMessage({
      type: "get-media",
      tabId,
    })) as MediaItem[] | undefined;
    media = (Array.isArray(found) ? found : [])
      .filter((m) => m && isSendablePageUrl(m.url, m.pageUrl || pageUrl))
      .slice(0, 200);
    for (const m of media) {
      if (m.kind !== "stream") selected.add(m.url);
    }
  } catch {
    media = [];
  }

  setMode(mode);
  void probeSizes();

  // docs/05 §11.1: the app answered media_supported for this page.
  // Offer the format picker in Getrix (probe with open_picker so
  // the app has the info; the user picks formats in the app UI).
  if (pageSupported && pageUrl) {
    $("supportedBar").classList.remove("hidden");
    $("supportedBtn").addEventListener("click", () => {
      // Deep-link the app's Media view: the app probes with yt-dlp and
      // shows the format picker (docs/05 §11.1.3).
      void tabsCreate({ url: mediaRouteUrl(pageUrl) }).catch(() => undefined);
      window.close();
    });
  }
}

void init();
