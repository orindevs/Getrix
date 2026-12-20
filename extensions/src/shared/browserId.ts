// Which browser this extension is running in (P0 per-browser heartbeat).
// The app cannot tell Chromium-family browsers apart from the native
// host alone — they share one extension ID and manifest — so the
// extension identifies itself on every envelope and the app tracks
// last-seen per browser. Detection is honest: anything unrecognised
// reports "chromium" only when Chromium branding is present, otherwise
// null (the app then shows the aggregate contact, labelled as such).

export type BrowserId =
  | "chrome"
  | "firefox"
  | "brave"
  | "edge"
  | "opera"
  | "vivaldi"
  | "chromium";

export interface BrowserSignals {
  userAgent: string;
  /** navigator.userAgentData.brands[].brand, when available. */
  brands?: string[];
  isFirefox?: boolean;
  /** navigator.brave.isBrave() result, when it has resolved. */
  isBrave?: boolean;
}

/** Pure detection from signals (unit-tested). Order matters: every
 *  Chromium fork also carries Chrome/ in its UA. */
export function detectBrowser(sig: BrowserSignals): BrowserId | null {
  const ua = sig.userAgent ?? "";
  const brands = (sig.brands ?? []).join(" ");
  if (sig.isFirefox || /Firefox\//.test(ua)) return "firefox";
  if (sig.isBrave || /Brave/.test(brands)) return "brave";
  if (/Edg\//.test(ua) || /Microsoft Edge/.test(brands)) return "edge";
  if (/OPR\//.test(ua) || /Opera/.test(brands)) return "opera";
  if (/Vivaldi\//.test(ua) || /Vivaldi/.test(brands)) return "vivaldi";
  if (/Google Chrome/.test(brands)) return "chrome";
  if (/Chromium/.test(brands)) return "chromium";
  // UA-only fallback: Chrome/ with no fork markers. Chromium builds also
  // send this, so without brands we cannot honestly claim "chrome".
  if (/Chrome\//.test(ua)) return "chromium";
  return null;
}

let cached: BrowserId | null | undefined;

/** Synchronous best-effort id for the envelope; Brave's async check
 *  refines the cache for subsequent messages. */
export function browserId(): BrowserId | null {
  if (cached !== undefined) return cached;
  try {
    const nav = navigator as Navigator & {
      userAgentData?: { brands?: { brand: string }[] };
      brave?: { isBrave?: () => Promise<boolean> };
    };
    const g = globalThis as { browser?: { runtime?: { getBrowserInfo?: unknown } } };
    cached = detectBrowser({
      userAgent: nav.userAgent ?? "",
      brands: nav.userAgentData?.brands?.map((b) => b.brand),
      isFirefox: Boolean(g.browser?.runtime?.getBrowserInfo),
    });
    // Brave hides from UA/brands on some builds; isBrave() is the
    // reliable signal, but it is async — update the cache when it lands.
    if (cached === "chromium" || cached === "chrome") {
      nav.brave?.isBrave?.()
        .then((yes) => { if (yes) cached = "brave"; })
        .catch(() => undefined);
    }
  } catch {
    cached = null;
  }
  return cached;
}
