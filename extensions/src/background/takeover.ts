// Download takeover (docs/05 section 3): pause the browser download,
// hand it to Getrix with cookies/referer/UA, and only cancel+erase
// the browser copy once the app accepted it. Any failure resumes the
// browser download untouched.
//
// Filename hold: with "Ask where to save each file before
// downloading" on — Brave's default, unlike Chrome/Edge — the
// browser opens its native Save dialog as soon as filename
// determination finishes, i.e. long before the app answers, and
// downloads.cancel() cannot close that already-open dialog. So
// onDeterminingFilename stashes suggest() (returning true) and the
// takeover verdict settles it: skip/failure releases suggest() so
// the browser prompts/saves exactly as it would have; a successful
// handoff cancels+erases first and never calls suggest(), so the
// Save dialog never appears. The ask-where setting can stay on.

import {
  downloadsCancel,
  downloadsErase,
  downloadsPause,
  downloadsRemoveFile,
  downloadsResume,
  downloadsSearch,
  notify,
  sessionGet,
  sessionSet,
} from "../shared/platform";
import { addDownload, NmRequestError } from "../shared/protocol";
import { loadSettings } from "../shared/settings";
import { basename, decideTakeover, hostOf } from "../shared/filters";
import { buildHeaders, trimReferrer } from "../shared/headers";
import { isSendablePageUrl } from "../shared/urlSafety";
import type { DownloadItemLite } from "../shared/types";

interface Bypass {
  tabId?: number;
  url?: string;
  expires: number;
}

const BYPASS_KEY = "getrix.bypasses";
const BYPASS_TTL_MS = 5000;
let bypasses: Bypass[] = [];
let bypassesLoaded: Promise<void> | null = null;

/** Bypasses persist in storage.session so an Alt-click survives SW
 * eviction between click and download creation (C-25/C-26). */
function loadBypasses(): Promise<void> {
  if (!bypassesLoaded) {
    bypassesLoaded = sessionGet<Bypass[]>(BYPASS_KEY)
      .then((stored) => {
        if (Array.isArray(stored)) {
          const now = Date.now();
          bypasses = stored.filter((b) => b && b.expires > now);
        }
      })
      .catch(() => undefined);
  }
  return bypassesLoaded;
}

export function registerBypass(tabId: number | undefined, url: string): void {
  void loadBypasses().then(() => {
    bypasses.push({ tabId, url, expires: Date.now() + BYPASS_TTL_MS });
    while (bypasses.length > 20) bypasses.shift();
    void sessionSet({ [BYPASS_KEY]: bypasses });
  });
}

async function consumeBypass(item: DownloadItemLite): Promise<boolean> {
  await loadBypasses();
  const now = Date.now();
  let hit = false;
  for (let i = bypasses.length - 1; i >= 0; i--) {
    const b = bypasses[i]!;
    if (b.expires < now) {
      bypasses.splice(i, 1);
      continue;
    }
    // C-25: an exact URL/finalUrl match, or same tab AND same host
    // (redirected Alt-click) — never tab alone, which bypassed
    // unrelated downloads from the same tab.
    const urlMatch =
      !!b.url && (b.url === item.url || b.url === item.finalUrl);
    const tabHostMatch =
      b.tabId !== undefined &&
      item.tabId !== undefined &&
      b.tabId === item.tabId &&
      !!b.url &&
      hostOf(b.url) !== "" &&
      hostOf(b.url) === hostOf(item.finalUrl || item.url);
    if (urlMatch || tabHostMatch) {
      bypasses.splice(i, 1);
      hit = true;
      break;
    }
  }
  void sessionSet({ [BYPASS_KEY]: bypasses });
  return hit;
}

/**
 * What to send the app (C-08): the final (post-redirect) URL, and a
 * filename ONLY when the browser has determined one. Sending a
 * basename-of-URL guess ("download", "download?file=a.zip") as an
 * explicit filename overrides the app's probed Content-Disposition
 * name, so unknown names are omitted and the desktop probes.
 */
export function takeoverTarget(item: DownloadItemLite): {
  url: string;
  filename?: string;
} {
  const url = item.finalUrl || item.url;
  const name = item.filename ? basename(item.filename) : "";
  return name ? { url, filename: name } : { url };
}

const inFlight = new Set<number>();

// Safe Browsing / dangerous-file verdict (finding 18): the browser
// sets DownloadItem.danger asynchronously. Cancelling+erasing
// before that verdict would silently bypass its warning, so a
// takeover waits for the verdict (bounded) BEFORE handing off, and
// a dangerous verdict leaves the download with the browser, whose
// warning UI then applies. "uncommon" also warns in the browser.
const DANGEROUS = new Set(["file", "url", "content", "uncommon", "host", "unwanted"]);
const SAFE_DANGER = new Set(["safe", "accepted"]);
export function dangerVerdict(danger: string | undefined): "dangerous" | "safe" | "unknown" {
  if (danger && DANGEROUS.has(danger)) return "dangerous";
  if (danger && SAFE_DANGER.has(danger)) return "safe";
  return "unknown";
}

const DANGER_WAIT_MS = 2500;
const DANGER_POLL_MS = 200;

/** Bounded wait for the danger verdict; "unknown" after the delay
 *  still proceeds (Firefox may never populate the field), but the
 *  erase is then delayed by this same window. */
export async function waitForDangerVerdict(
  id: number,
  initial: string | undefined,
  deps: {
    search?: typeof downloadsSearch;
    sleep?: (ms: number) => Promise<void>;
    waitMs?: number;
  } = {},
): Promise<"dangerous" | "safe" | "unknown"> {
  const first = dangerVerdict(initial);
  if (first !== "unknown") return first;
  const search = deps.search ?? downloadsSearch;
  const sleep = deps.sleep ?? ((ms: number) => new Promise<void>((r) => setTimeout(r, ms)));
  const deadline = Date.now() + (deps.waitMs ?? DANGER_WAIT_MS);
  while (Date.now() < deadline) {
    await sleep(Math.min(DANGER_POLL_MS, Math.max(0, deadline - Date.now())));
    const row = await search(id).then((rows) => rows[0]).catch(() => undefined);
    const v = dangerVerdict(row?.danger);
    if (v !== "unknown") return v;
    if (row?.state === "complete") return "safe"; // finished under browser checks
  }
  return "unknown";
}

// --- filename hold (see header) ---------------------------------------
// Bounded so a stalled verdict (SW eviction, hung app) can never
// wedge a browser download forever: on expiry the hold releases and
// the browser behaves as it did before this listener existed.
// addDownload itself times out at 2.8 s, so 10 s is generous.
const FILENAME_HOLD_MS = 10_000;
const SETTLED_KEEP_MS = 30_000;

type SuggestFn = (suggestion?: { filename?: string }) => void;
const pendingSuggest = new Map<number, { suggest: SuggestFn; timer: unknown }>();
/** Verdicts for ids whose onDeterminingFilename may still arrive
 * after handleDownloadCreated settled (event order is not
 * guaranteed): "release" suggests at once, "taken" never does. */
const settledFilename = new Map<number, "release" | "taken">();

function later(ms: number, fn: () => void): unknown {
  const t = setTimeout(fn, ms) as unknown as { unref?: () => void };
  t?.unref?.(); // node tests must not wait on hold timers
  return t;
}

function markSettled(id: number, verdict: "release" | "taken"): void {
  settledFilename.set(id, verdict);
  later(SETTLED_KEEP_MS, () => settledFilename.delete(id));
}

/** Browser keeps the download: let filename determination finish
 * (this is what opens the Save dialog when ask-where is on). */
function releaseFilename(id: number): void {
  markSettled(id, "release");
  const pending = pendingSuggest.get(id);
  if (!pending) return;
  pendingSuggest.delete(id);
  clearTimeout(pending.timer as never);
  pending.suggest();
}

/** Getrix took the download and the browser copy is cancelled+
 * erased: drop the hold WITHOUT suggesting, or the browser would
 * still open its Save dialog for a download that no longer exists. */
function dropFilename(id: number): void {
  markSettled(id, "taken");
  const pending = pendingSuggest.get(id);
  if (!pending) return;
  pendingSuggest.delete(id);
  clearTimeout(pending.timer as never);
}

/**
 * downloads.onDeterminingFilename listener. Must be registered
 * synchronously at background top level (C-02) and return true to
 * keep the suggest channel open while the verdict is pending.
 */
export function handleDeterminingFilename(
  item: DownloadItemLite,
  suggest: SuggestFn,
): boolean {
  const settled = settledFilename.get(item.id);
  if (settled === "release") {
    suggest();
    return false;
  }
  if (settled === "taken" || pendingSuggest.has(item.id)) {
    return true; // already cancelled/erased (or duplicate): never suggest
  }
  const timer = later(FILENAME_HOLD_MS, () => releaseFilename(item.id));
  pendingSuggest.set(item.id, { suggest, timer });
  return true;
}

export async function handleDownloadCreated(
  item: DownloadItemLite,
): Promise<void> {
  if (inFlight.has(item.id)) return; // dedupe re-delivery (C-09)
  inFlight.add(item.id);
  let paused = false;
  try {
    // C-02: never decide on default settings before storage loads.
    const settings = await loadSettings();
    const target = takeoverTarget(item);
    const displayName = target.filename ?? hostOf(target.url) ?? "download";
    const verdict = decideTakeover(
      {
        url: target.url,
        filename: target.filename ?? "",
        mime: item.mime,
        fileSize: item.fileSize,
      },
      settings,
      await consumeBypass(item),
    );
    if (verdict.action === "skip") {
      releaseFilename(item.id);
      return;
    }
    // Redirect-to-private / credential-URL guard (finding 19): a
    // public page must not bounce the app onto a LAN target. A
    // download the user started on that same LAN site still works.
    const initiator = item.referrer || item.url;
    if (!isSendablePageUrl(target.url, initiator)) {
      releaseFilename(item.id);
      return;
    }
    if (dangerVerdict(item.danger) === "dangerous") {
      // Leave it with the browser so its danger warning shows.
      releaseFilename(item.id);
      return;
    }

    // Freeze the browser download while the app decides. If it
    // already completed (small/fast file), keep the browser copy —
    // handing off too would download a second copy (C-09).
    try {
      await downloadsPause(item.id);
      paused = true;
    } catch {
      const state = await downloadsSearch(item.id)
        .then((rows) => rows[0]?.state)
        .catch(() => undefined);
      if (state === "complete") {
        releaseFilename(item.id);
        return;
      }
    }

    // Wait (bounded) for Safe Browsing's verdict while paused;
    // dangerous => hand back to the browser untouched.
    if ((await waitForDangerVerdict(item.id, item.danger)) === "dangerous") {
      releaseFilename(item.id);
      if (paused) await downloadsResume(item.id).catch(() => undefined);
      return;
    }

    try {
      const headers = await buildHeaders(target.url, {
        referer: item.referrer || (target.url !== item.url ? item.url : undefined),
        initiator,
        settings,
      });
      const row = await addDownload(
        {
          url: target.url,
          ...(target.filename ? { filename: target.filename } : {}),
          referer: trimReferrer(item.referrer || undefined, target.url),
          headers: Object.keys(headers).length ? headers : undefined,
        },
        2800,
      );
      if (!row?.id) throw new Error("app did not return a download id");
      // Final verdict re-check before cancel/erase: if danger
      // landed after the app accepted, keep the browser copy
      // (resumed so its warning can surface) instead of erasing
      // the evidence. The app copy is already queued; the user
      // can remove either.
      const late = await downloadsSearch(item.id)
        .then((rows) => rows[0])
        .catch(() => undefined);
      if (dangerVerdict(late?.danger) === "dangerous" && late?.state !== "complete") {
        releaseFilename(item.id);
        await downloadsResume(item.id).catch(() => undefined);
        notify(
          "Browser flagged this download",
          `Your browser marked ${displayName} as potentially dangerous. Getrix also queued it — review both before opening.`,
        );
        return;
      }
      try {
        await downloadsCancel(item.id);
      } catch {
        // Completed while the app accepted: remove the browser file
        // so exactly one copy remains (best effort, C-09).
        if (late?.state === "complete") {
          await downloadsRemoveFile(item.id).catch(() => undefined);
        }
      }
      await downloadsErase(item.id).catch(() => undefined);
      // Browser copy is gone: drop the filename hold unsuggested so
      // no Save dialog opens for it (Brave ask-where default).
      dropFilename(item.id);
    } catch (e) {
      // App refused/unreachable: hand the download back untouched —
      // release the filename hold first so the browser can prompt
      // for a location, then resume.
      releaseFilename(item.id);
      await downloadsResume(item.id).catch(() => undefined);
      if (settings.notifyOnTakeoverFailure) {
        notify(
          "Getrix is not reachable",
          `Kept the browser download for ${displayName}. Open Getrix, then download again.`,
        );
      }
      void (e instanceof NmRequestError ? e.message : String(e));
    }
  } catch {
    // Unexpected failure before a verdict (settings/bypass/decision):
    // never leave the filename hold or a paused download wedged.
    releaseFilename(item.id);
    if (paused) await downloadsResume(item.id).catch(() => undefined);
  } finally {
    inFlight.delete(item.id);
  }
}
